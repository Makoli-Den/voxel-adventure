//! Rendering layer.
//!
//! This is the only crate that knows about the graphics API. The rest of the
//! game talks to it through the [`Renderer`] trait, so the backend can be
//! replaced (for example by a fallback for old devices) without touching other layers.

mod chunk_push;
mod depth_mode;
mod draw_list;
mod error;
mod face_culling;
mod frame_uniform;
mod frustum;
mod interface;
mod mipmap;
mod overlay;
mod pack_plan;
mod pool_allocator;
mod shader;
mod shader_pack;
mod stats;
mod texture;
mod tile_box;
mod view;
mod vulkan;

use std::sync::Arc;

use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

pub use depth_mode::{D24_MAX_HORIZON, DepthMode};
pub use error::RenderError;
pub use overlay::OverlayRect;
pub use pack_plan::check_shader_pack;
pub use shader::{ShaderSource, ShaderSources};
pub use shader_pack::{
    Effect, EffectStages, Need, SHADER_API_VERSION, SHADOW_DISTANCE_RANGE, SHADOW_RESOLUTION_RANGE,
    ShaderPack, SkippedEffect, Sun,
};
pub use stats::{LOD_LEVEL_COUNT, RenderStats};
pub use texture::TextureLayers;
pub use view::{CameraView, Fog};

/// What the game needs from a renderer.
pub trait Renderer {
    /// Tells the renderer that the window changed size, in physical pixels.
    ///
    /// Cheap to call: the swapchain is rebuilt lazily on the next frame.
    /// A size of zero (minimized window) pauses drawing.
    fn resize(&mut self, width: u32, height: u32);

    /// Draws and presents one frame.
    ///
    /// # Errors
    /// Returns an error if the GPU or the window surface fails irrecoverably.
    /// After an error the renderer must not be used again: drop it. A frame that failed
    /// halfway may leave a fence that is never signaled, so the next frame would wait for
    /// it forever, and the freeing of replaced meshes is only proven safe for frames that
    /// were fully submitted. Dropping is always safe: it waits for the GPU first.
    fn render_frame(&mut self) -> Result<(), RenderError>;

    /// Human-readable name of the GPU in use.
    fn device_name(&self) -> &str;

    /// Adds or replaces the mesh of the tile `tile`: a chunk (`TilePos::chunk(pos)`, level 0)
    /// or a level-of-detail tile, given as its packed quads ([`vox_world::ChunkQuad`], 8 bytes
    /// each, as `vox_world::ChunkMesh::pack_quads` makes them) grouped by face direction in
    /// [`vox_world::Face::ALL`] order, `face_quads[i]` quads of each, then `water_quads`
    /// translucent water quads (decision 0020). No quads removes the entry.
    ///
    /// The water quads are drawn after every opaque quad of the frame, blended over them with
    /// the depth test on but no depth write and no face culling, one draw per mesh, the meshes
    /// sorted far to near by the centre of their box. Their alpha comes from the water depth
    /// in cells the quad carries in word 1, bits 16..22 (opaque quads keep them zero).
    ///
    /// Quad cells count **cells** of the tile, `0..=32` per axis at the corners, each cell
    /// [`vox_world::cell_extent`]`(tile.level())` blocks per axis (one block for a chunk): the
    /// renderer places a corner at `tile.origin() + position * cell extent`, axis by axis, and
    /// repeats the textures once per block, so a face one cell of 4 blocks wide shows four
    /// texture repeats. Every tile of
    /// every level is drawn by the same pipeline from the same pool.
    ///
    /// Every tile that has a mesh is drawn each frame unless its box lies entirely outside
    /// the camera's view (frustum culling). The box spans the whole tile on X and Z
    /// ([`vox_world::TilePos::extent`] blocks) and on Y only the mesh's own corners, taken
    /// once here, so the thin band of terrain in a tall tile is tested as such. Of a drawn
    /// mesh only the face directions the camera can be in front of are drawn (per-direction
    /// culling), which is why the quads must be grouped as `face_quads` says; the greedy
    /// mesher does that. The quads are copied into one shared mesh pool; a replaced mesh's
    /// range is returned to the pool a few frames later, once no frame in flight can read it,
    /// so this does not wait for the GPU unless the pool is full.
    ///
    /// # Errors
    /// Returns [`RenderError::InvalidMesh`] if `face_quads` and `water_quads` do not add up to
    /// the quads or there are more quads than a chunk can have (98,304, a checkerboard), and
    /// [`RenderError::OutOfMeshMemory`] if the pool has no room left even after waiting for
    /// the GPU, or if the tile is new and the renderer already holds 8,192 meshes. Another
    /// error if waiting for the GPU fails. The tile's previous mesh is kept in every case.
    fn set_tile_mesh(
        &mut self,
        tile: vox_world::TilePos,
        quads: &[vox_world::ChunkQuad],
        face_quads: [u32; vox_world::Face::COUNT],
        water_quads: u32,
    ) -> Result<(), RenderError>;

    /// Removes the mesh of the tile `tile`, if there is one. Does nothing otherwise. Cheap:
    /// the mesh's pool range is returned a few frames later, without a driver call.
    fn remove_tile_mesh(&mut self, tile: vox_world::TilePos);

    /// Sets the camera the next frames are drawn from, see [`CameraView`].
    ///
    /// The matrix is that of the camera placed at the world origin (no translation) and must
    /// already produce Vulkan clip space (Y down, depth 0..1) with the depth mapping
    /// [`Self::depth_mode`] reports: near at 0 and far at 1 for [`DepthMode::Standard`], near
    /// at 1 and far at 0 for [`DepthMode::Reversed`] (the same perspective with near and far
    /// swapped). The renderer draws everything
    /// relative to [`CameraView::position`]: it places each tile by its origin minus the
    /// position, computed on the CPU, so the picture stays precise far from the world origin.
    /// Frustum culling follows the matrix, far plane included. Until this is called, the
    /// identity matrix at the world origin is used.
    fn set_camera(&mut self, camera: &CameraView);

    /// Sets the distance fog of the next frames, see [`Fog`]: chunk faces fade into
    /// [`Fog::color`], which the frame is cleared to: a haze by distance plus an edge fade between
    /// `start` and `end` blocks from the camera, so terrain that ends at `end` has no visible
    /// edge. An edge fade that is not [`Fog::is_enabled`] (for example `end <= start`) is off,
    /// and so is a haze distance that is not positive; [`Fog::OFF`] is the state until this is
    /// called. The overlay is never fogged. Cheap (it only stores the value), so it may be
    /// called every frame.
    fn set_fog(&mut self, fog: Fog);

    /// How this renderer maps distance to depth; fixed for its whole life. The game builds
    /// the projection of [`Self::set_camera`] to match, and keeps its horizon within
    /// [`DepthMode::max_horizon`]: reversed Z on a 32-bit float depth buffer where the device
    /// has one (no limit), otherwise standard depth with the horizon capped at
    /// [`D24_MAX_HORIZON`] blocks (decision 0015, "Depth precision").
    fn depth_mode(&self) -> DepthMode;

    /// Replaces the overlay. The rectangles are drawn on top of everything else, in slice
    /// order (later ones over earlier ones), blended by their alpha. An empty slice removes
    /// the overlay.
    ///
    /// Coordinates are window pixels from the top-left corner of the drawing area, see
    /// [`OverlayRect`]. Every frame maps them with the current swapchain size, so after a
    /// resize the rectangles keep their size in pixels and nothing needs to be set again.
    /// Rectangles with a width or height of zero or less are skipped. The previous
    /// overlay's GPU memory is freed a few frames later, once no frame in flight can use
    /// it, so this never waits for the GPU; it is cheap enough to call several times a
    /// second. The overlay is not counted in [`RenderStats`].
    ///
    /// If the window's image format cannot blend (Vulkan guarantees blending for the
    /// common 8-bit formats the renderer prefers, so this is rare), the overlay is drawn
    /// opaque and alpha is ignored: even a rectangle with alpha 0 is drawn solid.
    ///
    /// # Errors
    /// Returns [`RenderError::InvalidOverlay`] if a coordinate or size is NaN or infinite,
    /// if there are too many rectangles (more than `u32::MAX / 6`, the vertex count a
    /// single draw takes, checked before anything is allocated), or if their vertices do
    /// not fit in memory; the whole batch is refused. Another error is returned if the GPU
    /// cannot allocate or fill the buffer. The previous overlay is kept in every case.
    fn set_overlay(&mut self, rects: &[OverlayRect]) -> Result<(), RenderError>;

    /// Replaces the block textures the chunk shaders sample: a 2D array, one layer per
    /// texture, repeated across each face and filtered with `NEAREST` (sharp texels up
    /// close). The caller passes the full-size pictures only; the renderer builds their mip
    /// chain (halved copies down to 1x1) and blends between levels, so distant faces show
    /// averaged colours instead of shimmering.
    ///
    /// Until this is called, a single-layer magenta and black checker is bound, so drawing
    /// is always valid. The pixels are copied to the GPU before this returns, so the caller
    /// may drop them afterwards.
    ///
    /// **Waits for the GPU:** the upload waits for its own copy to finish, then for the whole
    /// device to go idle before the new texture replaces the old one, because frames in
    /// flight may still sample the old one. Meant for startup and pack reloads, never for
    /// every frame.
    ///
    /// # Errors
    /// Returns [`RenderError::InvalidTextures`] if the size is not a power of two or above
    /// [`TextureLayers::MAX_SIZE`], the layer count is zero or above
    /// [`TextureLayers::MAX_LAYERS`] or the device's limit, or the pixel slice does not have
    /// exactly the expected length; nothing is allocated then. Also if the mip chain (a
    /// third more than the pixels) does not fit into memory. Another error is returned if
    /// the GPU cannot allocate or upload the image, or if waiting for the GPU to go idle
    /// before the swap fails (the new image is then freed and the old one stays bound). The
    /// previous textures are kept in every case.
    fn set_block_textures(&mut self, textures: &TextureLayers<'_>) -> Result<(), RenderError>;

    /// Makes `pack` the active shader pack (decision 0021), or switches back to the built-in
    /// frame with `None`. Returns the effects that do not run, each with the reason: a
    /// missing need, a stage another effect already fills, a stage the window cannot run
    /// (post passes need a sampleable window format, additive quads a blendable one), a
    /// shadow setting out of range, or a shader that does not compile, check or link. Their
    /// stages keep the built-in shaders; the other effects run.
    ///
    /// The frame then runs in the fixed order: the shadow pass, the main pass (opaque, water,
    /// sky, additive), up to eight post passes, the overlay. Without post passes the main pass
    /// draws into the window as without a pack; without any effect nothing is allocated.
    ///
    /// **Waits for the GPU** (device idle) before it replaces the pack's objects, and may
    /// rebuild the window's images: meant for startup and a menu action, never per frame.
    ///
    /// # Errors
    /// A backend error if waiting for the GPU fails (nothing changed then), or if the GPU
    /// cannot create the pack's pipelines, targets or sets (no pack is active then; the
    /// built-in frame keeps working).
    fn set_shader_pack(
        &mut self,
        pack: Option<&ShaderPack>,
    ) -> Result<Vec<SkippedEffect>, RenderError>;

    /// Sets the sun the shader pack's stages read (`Frame::sun`) and the shadow pass looks
    /// from; [`Sun::NOON`] until called. Cheap (it only stores the value), so it may be called
    /// every frame. The built-in shaders do not read it.
    fn set_sun(&mut self, sun: Sun);

    /// What the renderer drew and how long the GPU took. Cheap: returns a copy.
    ///
    /// The overlay ([`Self::set_overlay`]) is not part of the counts.
    ///
    /// The draw counts describe the most recently recorded frame: the last call to
    /// [`Self::render_frame`] that built GPU commands, whether or not presenting it
    /// succeeded. Calls that draw nothing because the window is minimized or its
    /// swapchain is being rebuilt do not change them.
    ///
    /// The GPU time belongs to the most recent finished frame: the newest frame that the
    /// renderer has proven finished (by waiting for it before reusing its per-frame
    /// resources) and whose timing it has read. That is usually a frame or two older than
    /// the one the counts describe. It is `None` until the first such frame, and forever
    /// on a device whose queue cannot write timestamps.
    fn stats(&self) -> RenderStats;
}

/// Creates the default renderer (Vulkan) that draws into `window`.
///
/// The renderer keeps the `Arc` alive for as long as it exists, which guarantees
/// the native window outlives the surface created from it.
///
/// `shaders` holds the GLSL text of every pipeline's shaders; the renderer reads no files,
/// so the caller decides where they come from (the game resolves them through its resource
/// packs). They are compiled and checked once, here.
///
/// # Errors
/// Returns an error if Vulkan is unavailable, no GPU can present to the window,
/// or a shader does not compile or does not fit its pipeline ([`RenderError::Shader`],
/// naming the shader by [`ShaderSource::name`]).
pub fn create_renderer<W>(
    window: Arc<W>,
    width: u32,
    height: u32,
    shaders: &ShaderSources,
) -> Result<Box<dyn Renderer>, RenderError>
where
    W: HasDisplayHandle + HasWindowHandle + Send + Sync + 'static,
{
    let renderer = vulkan::VulkanRenderer::new(window, width, height, shaders)?;
    Ok(Box::new(renderer))
}
