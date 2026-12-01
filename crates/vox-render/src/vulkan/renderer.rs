//! The Vulkan renderer: owns every Vulkan object and runs the frame loop.

use std::any::Any;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use ash::vk;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use vox_world::{ChunkQuad, Face, INDICES_PER_QUAD, TilePos};

use super::NO_TIMEOUT;
use super::buffer::Buffer;
use super::chunk_sets::{ChunkSets, SetBuffers};
use super::context::{Context, Surface};
use super::depth;
use super::draws::{COMMANDS_OFFSET, DrawBuffers, ENTRIES_BYTES};
use super::frames::{FRAMES_IN_FLIGHT, FrameSlot, Frames};
use super::gpu::Gpu;
use super::mesh::{GpuMesh, MeshPool};
use super::overlay::GpuOverlay;
use super::pack::{self, PackContext, PackState, PackSupport, PostChain, ShadowPass};
use super::pipeline::{self, Pipeline};
use super::render_pass::RenderPass;
use super::retired::{self, Retired};
use super::swapchain::{self, Swapchain};
use super::texture::TextureArray;
use super::timestamps::{
    self, ADDITIVE_END_QUERY, CHUNKS_END_QUERY, FrameTimes, POST_END_QUERY, SHADOW_END_QUERY,
    SKY_END_QUERY, WATER_END_QUERY,
};
use crate::chunk_push::frame_bytes;
use crate::draw_list::{
    DRAW_COMMAND_BYTES, DrawCommand, DrawList, DrawPath, FIRST_INDEX, INSTANCE_COUNT,
    MAX_MESH_QUADS, MAX_MESHES, quad_index_bytes,
};
use crate::face_culling::{QuadRange, visible_ranges};
use crate::frame_uniform::{self, FrameValues, light_view_projection};
use crate::frustum::Frustum;
use crate::interface::RESOURCE_SET;
use crate::interface::chunk;
use crate::interface::pack::{ADDITIVE_VERTICES_PER_INSTANCE, FRAME_SET, FULLSCREEN_VERTICES};
use crate::overlay::window_size_bytes;
use crate::pack_plan;
use crate::texture::{missing_texture, missing_texture_pixels};
use crate::tile_box::placement;
use crate::{
    CameraView, DepthMode, Fog, OverlayRect, RenderError, RenderStats, Renderer, ShaderPack,
    ShaderSources, SkippedEffect, Sun, TextureLayers,
};

/// Where the viewport's depth range ends, in both depth modes: the projection maps the view
/// volume to depths 0 to 1, and which end is near is up to `DepthMode`.
const MAX_DEPTH: f32 = 1.0;

/// The sun's matrix while no shadow stage runs: `Frame::light_view_projection` is then unused.
const NO_LIGHT: [[f32; 4]; 4] = CameraView::IDENTITY.view_projection;

/// Draws into a window with Vulkan.
///
/// A frame is the chunk meshes in front of a plain fog color, then their water blended over
/// them, then the overlay on top. A shader pack (decision 0021) adds a shadow pass before,
/// the sky and additive quads after the water, and post passes before the overlay.
pub struct VulkanRenderer {
    // Rust drops fields in declaration order, so each object comes before the
    // ones it depends on: buffers, framebuffers (in the swapchain) and the pipelines
    // before the render pass, the pipelines before the descriptor sets (their layout names
    // the set layout), the sets before the texture array and the buffers they point at,
    // everything before the device. Do not reorder.
    frames: Frames,
    /// The meshes that are candidates for drawing every frame (those outside the view are
    /// skipped), one per chunk or tile that has something to draw. Their quads live in
    /// `mesh_pool`.
    meshes: HashMap<TilePos, GpuMesh>,
    /// The overlay drawn over every frame, `None` while there is none.
    overlay: Option<GpuOverlay>,
    /// Buffers of replaced overlays that frames in flight may still read.
    retired: Retired<Buffer>,
    /// The active shader pack's objects; `None` without a pack (the built-in frame). Before
    /// the swapchain (its framebuffers use the swapchain's views) and the chunk sets.
    pack: Option<PackState>,
    /// `None` while the window has no area to draw into (minimized).
    swapchain: Option<Swapchain>,
    chunk_pipeline: Pipeline,
    /// Draws the water quads after the opaque ones (decision 0020).
    water_pipeline: Pipeline,
    overlay_pipeline: Pipeline,
    /// The descriptor sets of chunk draws, one per frame slot; they always point at
    /// `block_textures`, `mesh_pool` and the slot's part of `draw_buffers`.
    chunk_sets: ChunkSets,
    /// The block textures: the missing picture until `set_block_textures` is called.
    block_textures: TextureArray,
    /// Every mesh's packed quads.
    mesh_pool: MeshPool,
    /// The shared index buffer every chunk draw reads (`crate::draw_list`).
    quad_indices: Buffer,
    /// Per frame slot: the frame's per-draw entries and indirect commands.
    draw_buffers: DrawBuffers,
    /// The draws of the frame being recorded; kept to reuse its memory.
    draw_list: DrawList,
    render_pass: RenderPass,
    gpu: Gpu,
    surface: Surface,
    context: Context,
    /// Keeps the native window alive for as long as the surface exists.
    _window: Arc<dyn Any + Send + Sync>,
    /// Window size in pixels, as last reported by [`Renderer::resize`].
    size: (u32, u32),
    /// Set when the swapchain no longer matches the window and must be rebuilt.
    needs_recreate: bool,
    /// How the depth buffer maps distance, chosen with its format; fixed for the renderer's
    /// life, so the pipeline's compare op and the clear value always match it.
    depth_mode: DepthMode,
    /// The camera, as given to [`Renderer::set_camera`].
    camera: CameraView,
    /// The fog, as given to [`Renderer::set_fog`].
    fog: Fog,
    /// Draw counts of the most recently recorded frame; its GPU times stay `None`.
    drawn: RenderStats,
    /// GPU times of the most recent frame whose timestamps were read.
    last_gpu_times: Option<FrameTimes>,
    /// The built-in shaders: the stages a pack does not replace, and the overlay of the post
    /// chain.
    shaders: ShaderSources,
    /// What the device allows a shader pack.
    pack_support: PackSupport,
    /// The sun, as given to [`Renderer::set_sun`].
    sun: Sun,
    /// When the renderer started, for `Frame::time`.
    started: Instant,
    /// When the last frame with a pack was recorded, for `Frame::time.y`.
    last_frame: Option<Instant>,
}

impl VulkanRenderer {
    /// Creates the renderer for `window`, whose current size is `width` by `height` pixels,
    /// with the GLSL text in `shaders`.
    ///
    /// If a step fails, the locals created so far are dropped in reverse order of
    /// creation, which is the same safe order as the struct fields. Nothing has been
    /// submitted to the GPU yet, so they can be destroyed right away.
    pub fn new<W>(
        window: Arc<W>,
        width: u32,
        height: u32,
        shaders: &ShaderSources,
    ) -> Result<Self, RenderError>
    where
        W: HasDisplayHandle + HasWindowHandle + Send + Sync + 'static,
    {
        let display = window.display_handle()?.as_raw();
        let window_handle = window.window_handle()?.as_raw();

        let context = Context::new(display)?;
        // SAFETY: the handles come from `window`, which this renderer keeps alive
        // (`_window`) for longer than the surface (see the field order).
        let surface = unsafe { Surface::new(&context, display, window_handle)? };
        let gpu = Gpu::new(&context, &surface)?;
        let format = swapchain::surface_format(&surface, &gpu)?;
        let (depth_format, depth_mode) = depth::depth_setup(&context, &gpu)?;
        let render_pass = RenderPass::new(gpu.device(), format, depth_format)?;
        let mesh_pool = MeshPool::new(&gpu)?;
        let quad_indices = Buffer::with_data(
            &gpu,
            vk::BufferUsageFlags::INDEX_BUFFER,
            &quad_index_bytes(MAX_MESH_QUADS),
        )?;
        let draw_buffers = DrawBuffers::new(&gpu)?;
        let set_buffers = SetBuffers {
            pool: mesh_pool.handle(),
            draws: &draw_buffers.handles(),
            // Lossless: a constant under a megabyte.
            entries_bytes: ENTRIES_BYTES as vk::DeviceSize,
        };
        let chunk_sets = ChunkSets::new(gpu.device(), &chunk::INTERFACE, &set_buffers)?;
        let chunk_pipeline = Pipeline::chunk(
            gpu.device(),
            &render_pass,
            shaders,
            chunk_sets.layout(),
            depth_mode,
        )?;
        let blending_supported = pipeline::supports_blending(&context, &gpu, format.format);
        let water_pipeline = Pipeline::water(
            gpu.device(),
            &render_pass,
            shaders,
            chunk_sets.layout(),
            depth_mode,
            blending_supported,
        )?;
        let overlay_pipeline =
            Pipeline::overlay(gpu.device(), &render_pass, shaders, blending_supported)?;
        let pack_support = PackSupport::new(
            &context,
            &gpu,
            format.format,
            depth_format,
            blending_supported,
        );
        let swapchain = Swapchain::new(
            &context,
            &surface,
            &gpu,
            &render_pass,
            (width, height),
            None,
            false,
        )?;
        let missing_pixels = missing_texture_pixels();
        let block_textures = TextureArray::upload(&gpu, &missing_texture(&missing_pixels))?;
        // SAFETY: the sets were never bound. The upload finished (fence) and left the view in
        // the shader-read layout; the array is stored next to the sets, which the field
        // order drops first.
        unsafe { chunk_sets.point_at(block_textures.view()) };
        let mut frames = Frames::new(&gpu)?;
        if let Some(swapchain) = &swapchain {
            // SAFETY: nothing has been submitted yet, so the GPU is idle.
            unsafe { frames.recreate_render_finished(swapchain.image_count())? };
        }

        Ok(Self {
            frames,
            meshes: HashMap::new(),
            overlay: None,
            retired: Retired::new(),
            pack: None,
            needs_recreate: swapchain.is_none(),
            depth_mode,
            swapchain,
            chunk_pipeline,
            water_pipeline,
            overlay_pipeline,
            chunk_sets,
            block_textures,
            mesh_pool,
            quad_indices,
            draw_buffers,
            draw_list: DrawList::new(),
            render_pass,
            gpu,
            surface,
            context,
            _window: window,
            size: (width, height),
            camera: CameraView::IDENTITY,
            fog: Fog::OFF,
            drawn: RenderStats::default(),
            last_gpu_times: None,
            shaders: shaders.clone(),
            pack_support,
            sun: Sun::NOON,
            started: Instant::now(),
            last_frame: None,
        })
    }

    /// Rebuilds the swapchain for the current window size.
    ///
    /// Returns `false` if the surface has no area right now; the old swapchain is kept
    /// and the caller should try again later.
    fn recreate_swapchain(&mut self) -> Result<bool, RenderError> {
        let Some(new) = Swapchain::new(
            &self.context,
            &self.surface,
            &self.gpu,
            &self.render_pass,
            self.size,
            self.swapchain.as_ref(),
            self.pack.as_ref().is_some_and(PackState::reads_depth),
        )?
        else {
            return Ok(false);
        };
        let image_count = new.image_count();

        // SAFETY: the device is alive. Waiting for idle makes it safe to destroy the old
        // swapchain with its framebuffers and views, and the per-image semaphores below.
        unsafe { self.gpu.device().device_wait_idle()? };
        // Idle means every submitted frame finished, so nothing retired is in use.
        self.release_all_retired();
        if let Some(pack) = &mut self.pack {
            // SAFETY: the GPU is idle, see above. Its framebuffers go before the old views.
            unsafe { pack.resize(&self.gpu, None)? };
        }
        self.swapchain = Some(new); // the old swapchain is destroyed here
        // SAFETY: the GPU is idle, see above.
        unsafe { self.frames.recreate_render_finished(image_count)? };
        self.rebuild_pack_targets()?;
        Ok(true)
    }

    /// Rebuilds the pack's screen targets for the current swapchain and points its sets at
    /// them. Call only while the GPU is idle (after `vkDeviceWaitIdle`).
    fn rebuild_pack_targets(&mut self) -> Result<(), RenderError> {
        if let Some(pack) = &mut self.pack {
            // SAFETY: the caller guarantees an idle GPU, so the old targets are not in use.
            unsafe { pack.resize(&self.gpu, self.swapchain.as_ref())? };
        }
        self.point_pack_sets(self.block_textures.view());
        Ok(())
    }

    /// After a pack change (GPU idle): rebuilds the swapchain if the depth image must start or
    /// stop being sampleable, else only the pack's targets; either way the pack's sets are
    /// pointed at its images. On error the caller drops the pack.
    fn fit_swapchain_to_pack(&mut self) -> Result<(), RenderError> {
        let depth_sampled = self.pack.as_ref().is_some_and(PackState::reads_depth);
        let swapchain_depth_sampled = self
            .swapchain
            .as_ref()
            .is_some_and(|swapchain| swapchain.depth().sample_view().is_some());
        if self.swapchain.is_some() && swapchain_depth_sampled != depth_sampled {
            // The depth image must be made again with or without sampling.
            if !self.recreate_swapchain()? {
                self.needs_recreate = true;
            }
        } else {
            self.rebuild_pack_targets()?;
        }
        Ok(())
    }

    /// Points the pack's sets at its current images and at `block_textures`. Call only while
    /// the GPU is idle (after `vkDeviceWaitIdle`).
    fn point_pack_sets(&self, block_textures: vk::ImageView) {
        if let Some(pack) = &self.pack {
            let sampler = self.chunk_sets.sampler();
            // SAFETY: the caller guarantees an idle GPU and every command buffer is recorded
            // and submitted in one `render_frame` call, so no command buffer uses the sets. The
            // block textures (stored by the caller) and the sampler belong to the renderer and
            // the chunk sets, which the field order drops after the pack; the swapchain is the
            // one the pack's targets were last built for.
            unsafe { pack.point_sets(block_textures, sampler, self.swapchain.as_ref()) };
        }
    }

    /// Lists the draws of the frame in `list`: of every mesh whose box the camera may see, the
    /// ranges of the face directions that can face it, then the water of those meshes far to
    /// near, then, if a shadow stage runs (`light`), the opaque quads of every chunk (level 0)
    /// whose box the sun's frustum may see. Returns the frame's counts of the camera's draws,
    /// without the draw calls, which depend on the submission path.
    // HOT PATH: runs every frame. Per mesh only its box relative to the camera is computed
    // (three subtractions in f64, a few multiplications and additions), tested against the
    // frustum and against the six face directions (per-direction culling), and at most four
    // draws are pushed into reserved space; then the water draws are sorted in place. With a
    // shadow stage a second loop tests the chunks against the sun's frustum. Nothing is
    // allocated.
    fn build_draws(
        list: &mut DrawList,
        meshes: &HashMap<TilePos, GpuMesh>,
        camera: &CameraView,
        light: Option<&Frustum>,
    ) -> RenderStats {
        list.clear();
        let mut drawn = RenderStats::default();
        // Planes, boxes and the camera (at the origin) are all camera-relative, so they agree.
        let frustum = Frustum::from_view_projection(&camera.view_projection);
        for (&tile, mesh) in meshes {
            let placed = placement(camera, tile, mesh.height());
            if !frustum.may_see_box(placed.min, placed.max) {
                continue;
            }
            let ranges = visible_ranges(placed.min, placed.max, mesh.face_groups());
            let water = mesh.water();
            if ranges.as_slice().is_empty() && water.count == 0 {
                continue;
            }
            drawn.count_mesh();
            for &range in ranges.as_slice() {
                list.push(mesh.first_quad(), range, placed.origin, placed.cell);
                drawn.count_draw(tile.level(), range.count * INDICES_PER_QUAD as u32);
            }
            // Water is drawn without per-direction culling: it is nearly all tops, and the
            // pipeline shows both sides.
            if water.count > 0 {
                let distance_squared = placed.distance_squared();
                list.push_water(
                    mesh.first_quad(),
                    water,
                    placed.origin,
                    placed.cell,
                    distance_squared,
                );
                drawn.count_draw(tile.level(), water.count * INDICES_PER_QUAD as u32);
            }
        }
        list.append_water();
        if let Some(light) = light {
            Self::push_shadow_draws(list, meshes, camera, light);
        }
        drawn
    }

    /// Lists one shadow draw of all opaque quads of every chunk (level 0; far tiles cast no
    /// shadows) whose box `light` may see (decision 0021, point 6), after the water draws.
    // HOT PATH: runs every frame while a shadow stage runs; per chunk one box and one frustum
    // test, at most one draw pushed into reserved space.
    fn push_shadow_draws(
        list: &mut DrawList,
        meshes: &HashMap<TilePos, GpuMesh>,
        camera: &CameraView,
        light: &Frustum,
    ) {
        for (&tile, mesh) in meshes {
            // The water quads follow the opaque ones, so `water().first` counts the opaque.
            let opaque = QuadRange {
                first: 0,
                count: mesh.water().first,
            };
            if tile.level() != 0 || opaque.count == 0 {
                continue;
            }
            let placed = placement(camera, tile, mesh.height());
            if light.may_see_box(placed.min, placed.max) {
                list.push(mesh.first_quad(), opaque, placed.origin, placed.cell);
            }
        }
    }

    /// Records one frame into the command buffer of `slot` (slot number `slot_index`) in the
    /// fixed pass order of decision 0021: the pack's shadow pass, if there is one; the main
    /// render pass, which clears the swapchain image `image_index` (or, with post passes, the
    /// scene image) to the fog colour and the depth buffer to the far plane, then draws the
    /// chunk and tile meshes from `self.draw_list`, opaque first and water after, then the
    /// pack's sky and additive quads; the pack's post passes; the overlay over the last pass.
    /// The render passes move every image to the layout its next user needs, so no barriers
    /// are recorded. If the slot has a query pool, a timestamp is written before the first
    /// command, after each pass (also a pass the frame does not run) and after the last
    /// command.
    ///
    /// The draw list must already be written into the slot's draw buffer, and with a pack its
    /// `Frame` into the slot's buffer. Returns the number of the camera's mesh draw calls.
    // HOT PATH: runs every frame. Everything lives on the stack, nothing is allocated; the
    // descriptor sets, the index buffer and the push constants are bound once per mesh pass
    // (opaque, water, shadow), then one indirect call per pass draws its meshes (or, without
    // multi-draw indirect, one direct call per command). Without a pack the passes are the
    // built-in ones and the extra timestamps follow each other.
    fn record_frame(
        &self,
        slot: FrameSlot,
        slot_index: usize,
        swapchain: &Swapchain,
        image_index: u32,
    ) -> Result<usize, RenderError> {
        let device = self.gpu.device();
        let command_buffer = slot.command_buffer;
        let extent = swapchain.extent();
        let area = pack::full_area(extent.width, extent.height);
        let pack = self.pack.as_ref();
        let post = pack.and_then(|pack| pack.post_chain(image_index));
        let (main_pass, framebuffer) = match &post {
            Some(chain) => chain.scene,
            None => (&self.render_pass, swapchain.framebuffer(image_index)),
        };
        let frame_set = pack.map(|pack| pack.frame_sets().scene_set(slot_index));
        let clear_values = [
            vk::ClearValue {
                color: vk::ClearColorValue {
                    float32: self.fog.color_values(),
                },
            },
            vk::ClearValue {
                depth_stencil: vk::ClearDepthStencilValue {
                    depth: self.depth_mode.far_depth(),
                    stencil: 0,
                },
            },
        ];
        let pass_info = vk::RenderPassBeginInfo::default()
            .render_pass(main_pass.handle())
            .framebuffer(framebuffer)
            .render_area(area)
            .clear_values(&clear_values);
        let begin_info = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        let mut draw_calls = 0;

        // SAFETY: the command buffer belongs to this device and is not in use (the frame's
        // fence was waited on; beginning implicitly resets it because the pool allows resets).
        // The framebuffer belongs to the acquired image (or to the pack's scene image, sized
        // like it) and was built for the main pass, which every main-pass pipeline's pass is
        // compatible with (same attachments and dependencies, `render_pass.rs`). Viewport and
        // scissor are set before the draws of each pass; every pipeline declares them
        // dynamic, so binding the next keeps them. The mesh draws are recorded by
        // `record_meshes`, whose contract this upholds (the lists are non-empty parts of the
        // draw list, with their index in it; `frame_set` is the pack's set of this slot,
        // present exactly when a pack pipeline can be bound). The sky and additive draws follow
        // `record_screen_draw`'s contract; the post chain and the shadow pass record their own
        // passes outside this one. The overlay draw follows all other draws, see
        // `record_overlay`. The query pool, when present, follows `mark`'s contract, and its
        // reset and the start and end writes lie outside every render pass.
        unsafe {
            device.begin_command_buffer(command_buffer, &begin_info)?;
            if let Some(pool) = slot.timestamps {
                timestamps::record_frame_start(device, command_buffer, pool);
            }
            if let (Some(shadow), Some(set)) = (pack.and_then(PackState::shadow), frame_set) {
                self.record_shadow_pass(command_buffer, slot_index, &shadow, set);
            }
            self.mark(slot, SHADOW_END_QUERY);
            device.cmd_begin_render_pass(command_buffer, &pass_info, vk::SubpassContents::INLINE);
            device.cmd_set_viewport(command_buffer, 0, &[full_viewport(extent)]);
            device.cmd_set_scissor(command_buffer, 0, &[area]);
            let opaque = self.draw_list.opaque_commands();
            if !opaque.is_empty() {
                let pipeline = pack.and_then(PackState::chunk);
                let pipeline = pipeline.unwrap_or(&self.chunk_pipeline);
                draw_calls +=
                    self.record_meshes(command_buffer, slot_index, pipeline, frame_set, 0, opaque);
            }
            self.mark(slot, CHUNKS_END_QUERY);
            let (water_start, water) = self.draw_list.water_commands();
            if !water.is_empty() {
                let pipeline = pack.and_then(PackState::water);
                let pipeline = pipeline.unwrap_or(&self.water_pipeline);
                draw_calls += self.record_meshes(
                    command_buffer,
                    slot_index,
                    pipeline,
                    frame_set,
                    water_start,
                    water,
                );
            }
            self.mark(slot, WATER_END_QUERY);
            if let (Some(sky), Some(set)) = (pack.and_then(PackState::sky), frame_set) {
                self.record_screen_draw(command_buffer, sky, set, FULLSCREEN_VERTICES, 1);
            }
            self.mark(slot, SKY_END_QUERY);
            if let (Some((additive, instances)), Some(set)) =
                (pack.and_then(PackState::additive), frame_set)
            {
                let vertices = ADDITIVE_VERTICES_PER_INSTANCE;
                self.record_screen_draw(command_buffer, additive, set, vertices, instances);
            }
            self.mark(slot, ADDITIVE_END_QUERY);
            match (&post, pack) {
                (Some(chain), Some(pack)) => {
                    device.cmd_end_render_pass(command_buffer);
                    self.record_post_chain(command_buffer, slot, slot_index, chain, pack, extent);
                }
                _ => {
                    self.mark(slot, POST_END_QUERY);
                    if let Some(overlay) = &self.overlay {
                        self.record_overlay(
                            command_buffer,
                            &self.overlay_pipeline,
                            overlay,
                            extent,
                        );
                    }
                    device.cmd_end_render_pass(command_buffer);
                }
            }
            if let Some(pool) = slot.timestamps {
                timestamps::record_frame_end(device, command_buffer, pool);
            }
            device.end_command_buffer(command_buffer)?;
        }
        Ok(draw_calls)
    }

    /// Writes the end timestamp `query` of a pass, if the slot has a query pool.
    ///
    /// # Safety
    /// `slot`'s command buffer is recording, its frame start was recorded into it (so the
    /// query was reset), and `query` is written once per frame.
    unsafe fn mark(&self, slot: FrameSlot, query: u32) {
        if let Some(pool) = slot.timestamps {
            // SAFETY: forwarded from the caller; the pool exists only if the queue writes
            // timestamps, and the fence wait proved its previous frame finished.
            unsafe {
                timestamps::record_pass_end(self.gpu.device(), slot.command_buffer, pool, query);
            }
        }
    }

    /// Records the shadow pass: clears the shadow map to the far end, then draws the shadow
    /// commands of `self.draw_list` with the shadow pipeline.
    ///
    /// # Safety
    /// `command_buffer` must be recording outside a render pass, for slot `slot_index`, whose
    /// draw buffer holds the draw list and whose pack set is `frame_set`.
    unsafe fn record_shadow_pass(
        &self,
        command_buffer: vk::CommandBuffer,
        slot_index: usize,
        shadow: &ShadowPass<'_>,
        frame_set: vk::DescriptorSet,
    ) {
        let device = self.gpu.device();
        let area = pack::full_area(shadow.side, shadow.side);
        let clear = [pack::shadow_clear_value()];
        let pass_info = vk::RenderPassBeginInfo::default()
            .render_pass(shadow.render_pass.handle())
            .framebuffer(shadow.framebuffer)
            .render_area(area)
            .clear_values(&clear);
        let (first, commands) = self.draw_list.shadow_commands();
        // SAFETY: the caller guarantees the recording state. The framebuffer was built for the
        // shadow pass and covers the area; the shadow pipeline was built for that pass, with
        // dynamic viewport and scissor set here. `record_meshes`' contract holds: the commands
        // are the non-empty shadow part of the draw list, with their index in it.
        unsafe {
            device.cmd_begin_render_pass(command_buffer, &pass_info, vk::SubpassContents::INLINE);
            device.cmd_set_viewport(command_buffer, 0, &[full_viewport(area.extent)]);
            device.cmd_set_scissor(command_buffer, 0, &[area]);
            if !commands.is_empty() {
                let pipeline = shadow.pipeline;
                let set = Some(frame_set);
                self.record_meshes(command_buffer, slot_index, pipeline, set, first, commands);
            }
            device.cmd_end_render_pass(command_buffer);
        }
    }

    /// Records the post passes of `chain`, each into its own render pass, then the overlay in
    /// the last one; writes the post end timestamp before the overlay.
    ///
    /// # Safety
    /// `command_buffer` (`slot`'s) must be recording outside a render pass, after the main pass
    /// into the chain's scene image; `pack` is the chain's pack and `extent` the swapchain's.
    unsafe fn record_post_chain(
        &self,
        command_buffer: vk::CommandBuffer,
        slot: FrameSlot,
        slot_index: usize,
        chain: &PostChain<'_>,
        pack: &PackState,
        extent: vk::Extent2D,
    ) {
        let device = self.gpu.device();
        let last = chain.pipelines.len() - 1;
        for (pass, pipeline) in chain.pipelines.iter().enumerate() {
            let (render_pass, framebuffer) = chain.output(pass);
            let pass_info = vk::RenderPassBeginInfo::default()
                .render_pass(render_pass.handle())
                .framebuffer(framebuffer)
                .render_area(pack::full_area(extent.width, extent.height));
            let set = pack.frame_sets().post_set(slot_index, pass);
            // SAFETY: the caller guarantees the recording state outside a render pass. The
            // post passes load nothing, so they need no clear values; the framebuffer belongs
            // to the pass's kind and is sized like the swapchain, whose viewport and scissor are
            // still set (dynamic state outlives render passes). The post pipelines and the
            // overlay pipeline were built for the post pass, which both variants are
            // compatible with. The set of pass `pass` reads the image the pass before wrote,
            // which its end dependency made visible.
            unsafe {
                device.cmd_begin_render_pass(
                    command_buffer,
                    &pass_info,
                    vk::SubpassContents::INLINE,
                );
                self.record_screen_draw(command_buffer, pipeline, set, FULLSCREEN_VERTICES, 1);
                if pass == last {
                    self.mark(slot, POST_END_QUERY);
                    if let Some(overlay) = &self.overlay {
                        self.record_overlay(command_buffer, chain.overlay, overlay, extent);
                    }
                }
                device.cmd_end_render_pass(command_buffer);
            }
        }
    }

    /// Records one draw of `vertices` vertices and `instances` instances without buffers with
    /// `pipeline` (a sky, additive or post pipeline), its set 1 `frame_set`.
    ///
    /// # Safety
    /// `command_buffer` must be recording inside a render pass `pipeline` is compatible with,
    /// viewport and scissor set; `frame_set` must be pointed at live images.
    // HOT PATH: up to ten times per frame with a pack; one bind of each kind and one draw.
    unsafe fn record_screen_draw(
        &self,
        command_buffer: vk::CommandBuffer,
        pipeline: &Pipeline,
        frame_set: vk::DescriptorSet,
        vertices: u32,
        instances: u32,
    ) {
        let device = self.gpu.device();
        // SAFETY: the caller guarantees the recording state and the set. The pipeline's layout
        // has set 1 at `FRAME_SET`, made from the set's layout, and no push constants; its
        // shaders read no vertex buffers, so the draw reads only the bound set.
        unsafe {
            device.cmd_bind_pipeline(
                command_buffer,
                vk::PipelineBindPoint::GRAPHICS,
                pipeline.handle(),
            );
            device.cmd_bind_descriptor_sets(
                command_buffer,
                vk::PipelineBindPoint::GRAPHICS,
                pipeline.layout(),
                FRAME_SET,
                &[frame_set],
                &[],
            );
            device.cmd_draw(command_buffer, vertices, instances, 0, 0);
        }
    }

    /// Records `commands`, the part of `self.draw_list` from command `first` on: binds
    /// `pipeline` (the chunk, water or shadow pipeline, built-in or a pack's, all built from
    /// the chunk set's layout), the descriptor set of slot `slot_index` (and `frame_set` for a
    /// pack pipeline) and the shared index buffer, pushes the frame's constants, then draws by
    /// the device's path. Returns the number of draw calls.
    ///
    /// # Safety
    /// `command_buffer` must be recording inside the render pass the pipeline was built for
    /// (or one compatible with it), with viewport and scissor set. `commands` must not be
    /// empty and must be `self.draw_list.commands()[first..first + commands.len()]`; the draw
    /// list must already be written into the draw buffer of slot `slot_index`, the slot this
    /// command buffer belongs to, and the meshes it was built from must still be in
    /// `self.meshes` (their pool ranges stay allocated until the frames that may read them
    /// have finished). `frame_set` must be the pack's set of the slot whenever
    /// `pipeline.reads_frame_set()`.
    // HOT PATH: runs two or three times per frame (opaque, water, shadow); one bind of each
    // kind, one 96-byte push, then one call (multi-draw indirect) or one per command (direct
    // loop).
    unsafe fn record_meshes(
        &self,
        command_buffer: vk::CommandBuffer,
        slot_index: usize,
        pipeline: &Pipeline,
        frame_set: Option<vk::DescriptorSet>,
        first: usize,
        commands: &[DrawCommand],
    ) -> usize {
        let device = self.gpu.device();
        let layout = pipeline.layout();
        let frame_push = frame_bytes(
            &self.camera.view_projection,
            self.fog.push_values(),
            self.fog.color_values(),
        );
        let sets = [
            self.chunk_sets.set(slot_index),
            frame_set.unwrap_or_default(),
        ];
        // The chunk set alone for a built-in pipeline, set 1 after it for a pack's.
        let bound = if pipeline.reads_frame_set() {
            &sets[..]
        } else {
            &sets[..1]
        };
        // Lossless: a list holds at most `MAX_DRAWS` commands, far below `u32::MAX`.
        let count = commands.len() as u32;
        let offset = COMMANDS_OFFSET + first * DRAW_COMMAND_BYTES;
        // SAFETY: the caller guarantees the recording state and the list. The pipeline, its
        // layout, the sets and the buffers belong to this device. The chunk set was allocated
        // with the set layout every mesh layout has at `RESOURCE_SET`, points at a live texture
        // array in the shader-read layout (updated only while the device is idle), the mesh
        // pool and this slot's entries; a pack pipeline's layout has set 1 right after it
        // (`FRAME_SET`), and the caller passes the pack's set for it. The frame push (bytes
        // 0..96, the stages of the range) is exactly the layout's only range. The index buffer was created with INDEX usage and
        // holds `MAX_MESH_QUADS` quads of UINT32 indices; every command reads
        // `6 * count <= 6 * MAX_MESH_QUADS` indices from index 0 (upload refuses larger
        // meshes) and moves them by `vertexOffset` onto quads of one live mesh range, inside the
        // pool; `firstInstance` numbers the draw, inside this slot's entries. Indirect path: the
        // device enabled `multiDrawIndirect` and `drawIndirectFirstInstance`, the draw buffer has
        // INDIRECT usage, the offset is a multiple of 4 (the commands region starts at one and
        // the command size is one), the stride is the command size (a multiple of 4, at least
        // 20) and `count` is at most `MAX_DRAWS`, below the 65,535 draws every device with the
        // feature takes; commands `first..first + count` lie inside the buffer.
        unsafe {
            device.cmd_bind_pipeline(
                command_buffer,
                vk::PipelineBindPoint::GRAPHICS,
                pipeline.handle(),
            );
            device.cmd_bind_descriptor_sets(
                command_buffer,
                vk::PipelineBindPoint::GRAPHICS,
                layout,
                RESOURCE_SET,
                bound,
                &[],
            );
            device.cmd_bind_index_buffer(
                command_buffer,
                self.quad_indices.handle(),
                0,
                vk::IndexType::UINT32,
            );
            device.cmd_push_constants(
                command_buffer,
                layout,
                pipeline.push_constant_stages(),
                0,
                &frame_push,
            );
            match self.gpu.draw_path() {
                DrawPath::MultiDrawIndirect => {
                    device.cmd_draw_indexed_indirect(
                        command_buffer,
                        self.draw_buffers.handle(slot_index),
                        // Lossless: under the slot's size of a few megabytes.
                        offset as vk::DeviceSize,
                        count,
                        DRAW_COMMAND_BYTES as u32,
                    );
                    1
                }
                DrawPath::DirectLoop => {
                    for command in commands {
                        device.cmd_draw_indexed(
                            command_buffer,
                            command.index_count,
                            INSTANCE_COUNT,
                            FIRST_INDEX,
                            command.vertex_offset,
                            command.first_instance,
                        );
                    }
                    commands.len()
                }
            }
        }
    }

    /// Records the overlay with `pipeline` (built for the pass being recorded): binds it,
    /// pushes the image size and draws every rectangle in one call. Not counted in the frame's
    /// [`RenderStats`].
    ///
    /// # Safety
    /// `command_buffer` must be recording inside the render pass `pipeline` was built for (or
    /// one compatible with it), after every other draw of the frame, with viewport and scissor
    /// set. `extent` must be the size of the framebuffer being drawn. `overlay` must stay alive
    /// until the GPU has finished the command buffer.
    // HOT PATH: runs every frame while an overlay is shown; one bind of each kind, one
    // 8-byte push and one draw, whatever the number of rectangles.
    unsafe fn record_overlay(
        &self,
        command_buffer: vk::CommandBuffer,
        pipeline: &Pipeline,
        overlay: &GpuOverlay,
        extent: vk::Extent2D,
    ) {
        let device = self.gpu.device();
        // SAFETY: the caller guarantees the recording state, the extent and the overlay
        // lifetime. The pipeline, its layout and the buffer belong to this device. The
        // push (bytes 0..8, the stages of the layout's only range) is made after binding
        // this pipeline, so it does not depend on what the mesh layouts left behind. The
        // buffer was created with VERTEX usage and holds exactly `vertex_count` vertices
        // of the stride the pipeline's binding declares, so the draw reads only inside it.
        unsafe {
            device.cmd_bind_pipeline(
                command_buffer,
                vk::PipelineBindPoint::GRAPHICS,
                pipeline.handle(),
            );
            device.cmd_push_constants(
                command_buffer,
                pipeline.layout(),
                pipeline.push_constant_stages(),
                0,
                &window_size_bytes(extent.width, extent.height),
            );
            device.cmd_bind_vertex_buffers(command_buffer, 0, &[overlay.buffer()], &[0]);
            device.cmd_draw(command_buffer, overlay.vertex_count(), 1, 0, 0);
        }
    }

    /// Parks the buffer of a replaced or removed overlay until no frame in flight can read it.
    fn retire(&mut self, buffer: Buffer) {
        self.retired.retire(buffer, self.frames.submitted());
        self.release_if_gpu_idle();
    }

    /// Frees every retired overlay buffer if a poll of the fences, without waiting, shows that
    /// all submitted frames finished. Otherwise leaves them for a later frame or poll.
    ///
    /// The frame loop frees retired buffers after its fence wait, but while no frames are
    /// drawn (the game does not even call `render_frame` while the window is minimized)
    /// that never happens. Polling here, where buffers are retired, keeps the list
    /// bounded by what changed since the GPU last went idle. Mesh ranges are not polled for
    /// (decision 0018): a full pool waits for the GPU instead, see `upload_mesh`.
    // HOT PATH: runs for every overlay change; two non-blocking fence queries.
    fn release_if_gpu_idle(&mut self) {
        // An error (a lost device) proves nothing; `render_frame` reports it next time.
        let all_signaled = self.frames.all_fences_signaled().unwrap_or(false);
        if let Some(completed) =
            retired::completed_when_polled(self.frames.submitted(), all_signaled)
        {
            self.retired.release(completed);
        }
    }

    /// Releases every retired overlay buffer and mesh range. Call only when every submitted
    /// frame is known to have finished (after `vkDeviceWaitIdle`).
    fn release_all_retired(&mut self) {
        let submitted = self.frames.submitted();
        self.retired.release(submitted);
        self.mesh_pool.release(submitted);
    }

    /// Uploads a mesh into the pool. If the pool is full, waits for the GPU to finish every
    /// frame, returns all retired ranges to it and tries once more: retired ranges pile up
    /// while no frames are drawn (a minimized window), and a wait is better than refusing the
    /// mesh.
    fn upload_mesh(
        &mut self,
        quads: &[ChunkQuad],
        face_quads: [u32; Face::COUNT],
        water_quads: u32,
    ) -> Result<Option<GpuMesh>, RenderError> {
        match GpuMesh::new(&mut self.mesh_pool, quads, face_quads, water_quads) {
            Err(RenderError::OutOfMeshMemory) => {
                // SAFETY: the device is alive; waiting has no other precondition.
                unsafe { self.gpu.device().device_wait_idle()? };
                // Idle means every submitted frame finished, so nothing retired is in use.
                self.release_all_retired();
                GpuMesh::new(&mut self.mesh_pool, quads, face_quads, water_quads)
            }
            result => result,
        }
    }

    /// Submits the frame's recorded commands to the GPU.
    fn submit(&self, slot: FrameSlot, render_finished: vk::Semaphore) -> Result<(), RenderError> {
        let device = self.gpu.device();
        let wait_semaphores = [slot.image_available];
        // Only the color output must wait for the image; the vertex work can start earlier.
        // The render pass's external dependency orders its layout change after this wait.
        let wait_stages = [vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT];
        let command_buffers = [slot.command_buffer];
        let signal_semaphores = [render_finished];
        let submit_info = vk::SubmitInfo::default()
            .wait_semaphores(&wait_semaphores)
            .wait_dst_stage_mask(&wait_stages)
            .command_buffers(&command_buffers)
            .signal_semaphores(&signal_semaphores);

        // SAFETY: the fence belongs to this device and its previous use finished (it was
        // waited on). It is reset only here, right before the submit that signals it again,
        // so a failure earlier in the frame can never leave it unsignaled.
        unsafe { device.reset_fences(&[slot.in_flight])? };
        // SAFETY: all handles belong to this device, the arrays outlive the call, and the
        // fence was just reset, so it is unsignaled.
        unsafe { device.queue_submit(self.gpu.queue(), &[submit_info], slot.in_flight)? };
        Ok(())
    }

    /// Queues the finished image for presentation.
    /// Returns `true` if the swapchain no longer fits the window and must be rebuilt.
    fn present(
        &self,
        swapchain: &Swapchain,
        render_finished: vk::Semaphore,
        image_index: u32,
    ) -> Result<bool, RenderError> {
        match swapchain.present(self.gpu.queue(), render_finished, image_index) {
            Ok(suboptimal) => Ok(suboptimal),
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => Ok(true),
            Err(error) => Err(error.into()),
        }
    }
}

impl Renderer for VulkanRenderer {
    fn resize(&mut self, width: u32, height: u32) {
        if (width, height) != self.size {
            self.size = (width, height);
            self.needs_recreate = true;
        }
    }

    fn render_frame(&mut self) -> Result<(), RenderError> {
        // A minimized window has no area to draw into.
        if self.size.0 == 0 || self.size.1 == 0 {
            return Ok(());
        }
        if self.needs_recreate {
            if !self.recreate_swapchain()? {
                return Ok(());
            }
            self.needs_recreate = false;
        }
        let Some(swapchain) = self.swapchain.as_ref() else {
            return Ok(());
        };

        let slot = self.frames.current_slot();
        // SAFETY: the fence belongs to this device. Waiting guarantees the GPU is done
        // with this slot's command buffer and semaphores.
        unsafe {
            self.gpu
                .device()
                .wait_for_fences(&[slot.in_flight], true, NO_TIMEOUT)?;
        }
        // The wait proved the slot's previous frame finished, so its timing can be read.
        if let Some(times) = self.frames.take_gpu_time()? {
            self.last_gpu_times = Some(times);
        }
        // The wait proved which frames are finished; mesh ranges and overlays only they used
        // can go now. Once per frame, however many meshes were replaced (decision 0018).
        let completed = retired::completed_after_wait(self.frames.submitted(), FRAMES_IN_FLIGHT);
        self.retired.release(completed);
        self.mesh_pool.release(completed);
        // SAFETY: the slot's fence was just waited on, so the frame that last used
        // `image_available` has consumed its signal: the semaphore is unsignaled and idle.
        let acquired = unsafe { swapchain.acquire_next_image(slot.image_available) };
        let image_index = match acquired {
            Ok((index, _suboptimal)) => index,
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                // The window changed under us; rebuild and try again next frame.
                self.needs_recreate = true;
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        };

        let recording = Instant::now();
        let slot_index = self.frames.current_index();
        let light = self
            .pack
            .as_ref()
            .and_then(PackState::shadow)
            .map(|shadow| {
                let position = self.camera.position;
                light_view_projection(position, self.sun.direction, shadow.distance, shadow.side)
            });
        if let Some(pack) = &mut self.pack {
            let now = Instant::now();
            let frame_time = self
                .last_frame
                .map_or(0.0, |last| (now - last).as_secs_f32());
            self.last_frame = Some(now);
            let extent = swapchain.extent();
            let values = FrameValues {
                camera: self.camera,
                sun: self.sun,
                fog: self.fog,
                depth_mode: self.depth_mode,
                resolution: [extent.width, extent.height],
                seconds: (now - self.started).as_secs_f64(),
                frame_time,
                light_view_projection: light.unwrap_or(NO_LIGHT),
            };
            let bytes = frame_uniform::frame_bytes(&values);
            // SAFETY: the slot's fence was just waited on, so its last frame finished, and its
            // command buffer is recorded only below, after this write.
            unsafe { pack.frame_sets_mut().write_frame(slot_index, &bytes) };
        }
        let light = light.as_ref().map(Frustum::from_view_projection);
        let mut drawn = Self::build_draws(
            &mut self.draw_list,
            &self.meshes,
            &self.camera,
            light.as_ref(),
        );
        // SAFETY: the slot's fence was just waited on, so its last frame finished, and its
        // command buffer is recorded only below, after this write.
        unsafe { self.draw_buffers.write(slot_index, &self.draw_list) };
        drawn.draw_calls = self.record_frame(slot, slot_index, swapchain, image_index)?;
        drawn.cpu_record_time = recording.elapsed();
        self.drawn = drawn;
        let render_finished = self.frames.render_finished(image_index);
        self.submit(slot, render_finished)?;
        // Counted right after the submit: from here on this frame may read the meshes, and
        // its timestamps (written whenever the slot has a pool) wait to be read.
        self.frames.advance();
        if self.present(swapchain, render_finished, image_index)? {
            self.needs_recreate = true;
        }
        Ok(())
    }

    fn device_name(&self) -> &str {
        self.gpu.name()
    }

    fn set_tile_mesh(
        &mut self,
        tile: TilePos,
        quads: &[ChunkQuad],
        face_quads: [u32; Face::COUNT],
        water_quads: u32,
    ) -> Result<(), RenderError> {
        let is_new = !quads.is_empty() && !self.meshes.contains_key(&tile);
        if is_new && self.meshes.len() >= MAX_MESHES {
            return Err(RenderError::OutOfMeshMemory);
        }
        // Upload first: if it fails, the old mesh stays and keeps being drawn.
        let old = match self.upload_mesh(quads, face_quads, water_quads)? {
            Some(new) => self.meshes.insert(tile, new),
            None => self.meshes.remove(&tile),
        };
        if let Some(old) = old {
            self.mesh_pool
                .retire(old.into_range(), self.frames.submitted());
        }
        Ok(())
    }

    // HOT PATH: hundreds of calls in one frame when the camera crosses a level border; a map
    // removal and a list push each, no driver call (decision 0018).
    fn remove_tile_mesh(&mut self, tile: TilePos) {
        if let Some(old) = self.meshes.remove(&tile) {
            self.mesh_pool
                .retire(old.into_range(), self.frames.submitted());
        }
    }

    fn set_overlay(&mut self, rects: &[OverlayRect]) -> Result<(), RenderError> {
        // Upload first: if it fails, the old overlay stays and keeps being drawn.
        let new = GpuOverlay::new(&self.gpu, rects)?;
        if let Some(old) = std::mem::replace(&mut self.overlay, new) {
            self.retire(old.into_buffer());
        }
        Ok(())
    }

    fn set_block_textures(&mut self, textures: &TextureLayers<'_>) -> Result<(), RenderError> {
        // Validate and upload first: if either fails, the old textures stay bound and keep
        // being drawn.
        let new = TextureArray::upload(&self.gpu, textures)?;
        // SAFETY: the device is alive. Frames in flight may still sample the old array
        // through the sets, which may not be updated while in use; idle ends that. If the
        // wait fails, the set is left alone and `new` is dropped: its upload was proven
        // finished (fence) and nothing else refers to it.
        unsafe { self.gpu.device().device_wait_idle()? };
        // Idle means every submitted frame finished, so nothing retired is in use.
        self.release_all_retired();
        // SAFETY: the device is idle and every command buffer is recorded and submitted in
        // the same `render_frame` call, so no command buffer uses the sets. The new array
        // finished its upload in the shader-read layout and is stored right below.
        unsafe { self.chunk_sets.point_at(new.view()) };
        self.point_pack_sets(new.view());
        // The old array is dropped here; the sets no longer point at it and the GPU is idle.
        self.block_textures = new;
        Ok(())
    }

    fn set_shader_pack(
        &mut self,
        pack: Option<&ShaderPack>,
    ) -> Result<Vec<SkippedEffect>, RenderError> {
        // Compile and check first: nothing changes on the GPU if every effect is skipped.
        let (plan, skipped) = match pack {
            Some(pack) => {
                let support = self.pack_support.capabilities;
                pack_plan::plan(pack, &self.shaders, support)
            }
            None => Default::default(),
        };
        // SAFETY: the device is alive. The old pack's objects may be in use by frames in
        // flight; idle ends that.
        unsafe { self.gpu.device().device_wait_idle()? };
        // Idle means every submitted frame finished, so nothing retired is in use.
        self.release_all_retired();
        self.pack = None;
        if !plan.is_empty() {
            let context = PackContext {
                gpu: &self.gpu,
                main_pass: &self.render_pass,
                chunk_layout: self.chunk_sets.layout(),
                depth_mode: self.depth_mode,
                support: self.pack_support,
                shaders: &self.shaders,
            };
            self.pack = Some(PackState::new(&context, &plan)?);
        }
        // A new pack's `Frame::time.y` starts from its own first frame.
        self.last_frame = None;
        if let Err(error) = self.fit_swapchain_to_pack() {
            // Its sets may not point at images yet; a pack with unwritten sets is never bound.
            self.pack = None;
            return Err(error);
        }
        Ok(skipped)
    }

    fn set_sun(&mut self, sun: Sun) {
        self.sun = sun;
    }

    fn set_camera(&mut self, camera: &CameraView) {
        self.camera = *camera;
    }

    fn set_fog(&mut self, fog: Fog) {
        self.fog = fog;
    }

    fn depth_mode(&self) -> DepthMode {
        self.depth_mode
    }

    fn stats(&self) -> RenderStats {
        RenderStats {
            gpu_time: self.last_gpu_times.map(|times| times.total),
            gpu_shadow_time: self.last_gpu_times.map(|times| times.shadow),
            gpu_chunk_time: self.last_gpu_times.map(|times| times.chunks),
            gpu_water_time: self.last_gpu_times.map(|times| times.water),
            gpu_sky_time: self.last_gpu_times.map(|times| times.sky),
            gpu_additive_time: self.last_gpu_times.map(|times| times.additive),
            gpu_post_time: self.last_gpu_times.map(|times| times.post),
            gpu_overlay_time: self.last_gpu_times.map(|times| times.overlay),
            ..self.drawn
        }
    }
}

impl Drop for VulkanRenderer {
    fn drop(&mut self) {
        // SAFETY: the device is alive. Waiting for idle means no GPU work still uses the
        // objects that the fields destroy next, retired buffers included. A failure here
        // cannot be handled in `drop`, and the process is shutting down anyway.
        unsafe {
            let _ = self.gpu.device().device_wait_idle();
        }
    }
}

/// A viewport covering the whole image, with the full `0..1` depth range (both depth modes).
fn full_viewport(extent: vk::Extent2D) -> vk::Viewport {
    vk::Viewport {
        x: 0.0,
        y: 0.0,
        // Exact: image sides are far below 2^24, where f32 starts to round integers.
        width: extent.width as f32,
        height: extent.height as f32,
        min_depth: 0.0,
        max_depth: MAX_DEPTH,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_covers_the_whole_image() {
        let viewport = full_viewport(vk::Extent2D {
            width: 1280,
            height: 720,
        });
        assert_eq!((viewport.x, viewport.y), (0.0, 0.0));
        assert_eq!((viewport.width, viewport.height), (1280.0, 720.0));
        assert_eq!((viewport.min_depth, viewport.max_depth), (0.0, 1.0));
    }
}
