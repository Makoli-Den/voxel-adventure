//! Chunk and tile meshes on the GPU (decision 0018): one mesh pool, a storage buffer every
//! mesh's packed quads live in, and the bookkeeping of one mesh in it.
//!
//! The pool is one mapped buffer of [`MESH_POOL_BYTES`]; the buddy allocator
//! (`crate::pool_allocator`) hands out its ranges. A replaced or removed mesh retires its range,
//! stamped with the frame count, and the frame loop returns the ranges proven finished to the
//! allocator once per frame, after its fence wait. No mesh has a buffer or an allocation of its
//! own, so adding and removing meshes never calls the driver.

use ash::vk;
use vox_world::{ChunkQuad, Face};

use super::buffer::MappedBuffer;
use super::gpu::Gpu;
use super::retired::Retired;
use crate::RenderError;
use crate::draw_list::MAX_MESH_QUADS;
use crate::face_culling::{FaceGroups, QuadRange};
use crate::pool_allocator::{MESH_POOL_BYTES, MESH_POOL_QUADS};
use crate::pool_allocator::{PoolAllocator, PoolRange, pool_quads_for_limit};
use crate::tile_box::MeshHeight;

/// Every mesh's packed quads in one storage buffer, and which of its ranges are in use.
pub struct MeshPool {
    buffer: MappedBuffer,
    allocator: PoolAllocator,
    /// Ranges of replaced and removed meshes that frames in flight may still read.
    retired: Retired<PoolRange>,
}

impl MeshPool {
    /// Creates the pool buffer, all of it free. It is [`MESH_POOL_BYTES`] unless the device's
    /// `maxStorageBufferRange` is smaller (the spec guarantees 128 MiB); then it shrinks to
    /// that limit, with a warning, because the shaders bind the whole pool.
    ///
    /// # Errors
    /// [`RenderError::OutOfMeshMemory`] if not even one largest block fits the limit.
    pub fn new(gpu: &Gpu) -> Result<Self, RenderError> {
        let quads = pool_quads_for_limit(u64::from(gpu.max_storage_buffer_range()));
        if quads == 0 {
            return Err(RenderError::OutOfMeshMemory);
        }
        if quads < MESH_POOL_QUADS {
            eprintln!(
                "warning: the GPU's maxStorageBufferRange is {} bytes, below the {MESH_POOL_BYTES} the mesh pool wants; the pool shrinks to {quads} quads and far terrain may be missing",
                gpu.max_storage_buffer_range()
            );
        }
        // Lossless: the pool is at most `MESH_POOL_BYTES`, far below `usize::MAX`.
        let size = quads as usize * ChunkQuad::BYTES;
        Ok(Self {
            buffer: MappedBuffer::new(gpu, vk::BufferUsageFlags::STORAGE_BUFFER, size)?,
            allocator: PoolAllocator::new(quads),
            retired: Retired::new(),
        })
    }

    /// The pool buffer, bound whole as the quads storage buffer.
    pub fn handle(&self) -> vk::Buffer {
        self.buffer.handle()
    }

    /// Copies `quads` into a free range and returns it, or `None` if no free range is large
    /// enough (or `quads` is longer than the largest block).
    // HOT PATH: runs for every uploaded mesh; O(log n) list work and one linear write.
    fn upload(&mut self, quads: &[ChunkQuad]) -> Option<PoolRange> {
        let count = u32::try_from(quads.len()).ok()?;
        let range = self.allocator.allocate(count)?;
        let offset = range.first_quad as usize * ChunkQuad::BYTES;
        // SAFETY: the range was just allocated. A range is free only once every frame that
        // could read it finished (`release`), so no GPU work reads these bytes.
        let bytes = unsafe {
            self.buffer
                .bytes_mut(offset, quads.len() * ChunkQuad::BYTES)
        };
        write_quads(bytes, quads);
        Some(range)
    }

    /// Parks `range`, which frames `0..submitted` may still read.
    pub fn retire(&mut self, range: PoolRange, submitted: u64) {
        self.retired.retire(range, submitted);
    }

    /// Returns every retired range no unfinished frame can read to the allocator, given that
    /// frames `0..completed` are known to be finished.
    // HOT PATH: once per frame; a pass over the ranges retired in the last few frames.
    pub fn release(&mut self, completed: u64) {
        let allocator = &mut self.allocator;
        self.retired
            .release_with(completed, |range| allocator.free(range));
    }
}

/// Writes `quads` into `out`, two little-endian `u32` words each, the order every supported
/// GPU reads.
// HOT PATH: runs for every mesh upload; a linear write into mapped memory.
fn write_quads(out: &mut [u8], quads: &[ChunkQuad]) {
    for (chunk, quad) in out.chunks_exact_mut(ChunkQuad::BYTES).zip(quads) {
        let [low, high] = quad.0.map(u32::to_le_bytes);
        chunk[..low.len()].copy_from_slice(&low);
        chunk[low.len()..].copy_from_slice(&high);
    }
}

/// Where the parts of a mesh of `quad_count` quads lie: the face groups `face_quads` counts,
/// then `water_quads` water quads.
///
/// # Errors
/// [`RenderError::InvalidMesh`] if the counts do not add up to `quad_count` or it is above
/// [`MAX_MESH_QUADS`]. Every frame draws ranges of these parts, so counts that disagree with
/// the quads would draw past them. Refused rather than drawn whole: the counts are part of
/// the mesh's contract, and a silent fallback would hide a broken mesher.
fn mesh_layout(
    quad_count: usize,
    face_quads: [u32; Face::COUNT],
    water_quads: u32,
) -> Result<(FaceGroups, QuadRange), RenderError> {
    let miscounted = || {
        RenderError::InvalidMesh(
            "the quads per face direction and the water quads do not add up to the quads",
        )
    };
    // Lossless: `usize` is at least 32 bits on every supported target.
    let opaque_count = quad_count
        .checked_sub(water_quads as usize)
        .ok_or_else(miscounted)?;
    let face_groups = FaceGroups::new(face_quads, opaque_count).ok_or_else(miscounted)?;
    // The shared index buffer covers this many quads per draw.
    if quad_count > MAX_MESH_QUADS as usize {
        return Err(RenderError::InvalidMesh(
            "more quads than a chunk mesh can have",
        ));
    }
    let water = QuadRange {
        // Lossless: below `MAX_MESH_QUADS`, checked above.
        first: opaque_count as u32,
        count: water_quads,
    };
    Ok((face_groups, water))
}

/// One chunk or tile mesh, ready to draw: its range of the pool and what culling needs.
pub struct GpuMesh {
    range: PoolRange,
    /// Copied at upload; the opaque draws of a frame are ranges of these groups.
    face_groups: FaceGroups,
    /// The water quads, after the groups; empty for a mesh without water.
    water: QuadRange,
    /// The corners' lowest and highest `y` (water included), taken at upload for the mesh's box.
    height: MeshHeight,
}

impl GpuMesh {
    /// Uploads `quads`: the opaque ones grouped by direction as `face_quads` counts them, then
    /// `water_quads` water quads. Returns `None` without quads (nothing to draw).
    ///
    /// # Errors
    /// [`RenderError::InvalidMesh`] if `face_quads` and `water_quads` do not add up to the quads
    /// or there are more than [`MAX_MESH_QUADS`]; [`RenderError::OutOfMeshMemory`] if the pool
    /// has no free range large enough. Nothing is written then.
    pub fn new(
        pool: &mut MeshPool,
        quads: &[ChunkQuad],
        face_quads: [u32; Face::COUNT],
        water_quads: u32,
    ) -> Result<Option<Self>, RenderError> {
        let (face_groups, water) = mesh_layout(quads.len(), face_quads, water_quads)?;
        let Some(height) = MeshHeight::of(quads) else {
            return Ok(None);
        };
        let range = pool.upload(quads).ok_or(RenderError::OutOfMeshMemory)?;
        Ok(Some(Self {
            range,
            face_groups,
            water,
            height,
        }))
    }

    /// The water quads among the mesh's quads, after every face group; `count` 0 without water.
    pub fn water(&self) -> QuadRange {
        self.water
    }

    /// The mesh's first quad in the pool.
    pub fn first_quad(&self) -> u32 {
        self.range.first_quad
    }

    /// Where the quads of each face direction lie among the mesh's quads; together they cover
    /// all of them, so every range drawn from them lies inside the mesh.
    pub fn face_groups(&self) -> &FaceGroups {
        &self.face_groups
    }

    /// The corners' lowest and highest `y` in cells, for the mesh's box (`crate::tile_box`).
    pub fn height(&self) -> MeshHeight {
        self.height
    }

    /// Gives up the mesh, keeping only its pool range, so it can be retired.
    pub fn into_range(self) -> PoolRange {
        self.range
    }
}

#[cfg(test)]
mod tests {
    use vox_world::TextureLayer;

    use super::*;

    #[test]
    fn quads_are_two_little_endian_words() {
        let quads = [ChunkQuad([0x0403_0201, 0x0000_0605]), ChunkQuad([7, 8])];
        let mut bytes = vec![0; 2 * ChunkQuad::BYTES];
        write_quads(&mut bytes, &quads);
        assert_eq!(bytes[..8], [1, 2, 3, 4, 5, 6, 0, 0]);
        assert_eq!(bytes[8..], [7, 0, 0, 0, 8, 0, 0, 0]);
    }

    #[test]
    fn the_water_quads_follow_the_face_groups() {
        let (_, water) = mesh_layout(10, [1, 0, 4, 0, 2, 0], 3).unwrap();
        assert_eq!(water, QuadRange { first: 7, count: 3 });
        let (_, none) = mesh_layout(7, [1, 0, 4, 0, 2, 0], 0).unwrap();
        assert_eq!(none.count, 0);
        let (_, only_water) = mesh_layout(5, [0; Face::COUNT], 5).unwrap();
        assert_eq!(only_water, QuadRange { first: 0, count: 5 });
    }

    #[test]
    fn counts_that_do_not_add_up_are_refused() {
        let invalid =
            |result: Result<_, RenderError>| matches!(result, Err(RenderError::InvalidMesh(_)));
        // Too few, too many, and more water quads than quads.
        assert!(invalid(mesh_layout(10, [1, 0, 4, 0, 2, 0], 2)));
        assert!(invalid(mesh_layout(10, [1, 0, 4, 0, 2, 0], 4)));
        assert!(invalid(mesh_layout(2, [0; Face::COUNT], 3)));
        assert!(invalid(mesh_layout(2, [0; Face::COUNT], u32::MAX)));
        let too_many = MAX_MESH_QUADS as usize + 1;
        assert!(invalid(mesh_layout(
            too_many,
            [0; Face::COUNT],
            too_many as u32
        )));
    }

    #[test]
    fn a_quad_is_eight_bytes() {
        let quad = ChunkQuad::new([1, 2, 3], 4, 5, Face::NegZ, TextureLayer(9));
        let mut bytes = vec![0; ChunkQuad::BYTES];
        write_quads(&mut bytes, &[quad]);
        assert_eq!(ChunkQuad::BYTES, 8);
        assert_eq!(bytes[..4], quad.0[0].to_le_bytes());
    }
}
