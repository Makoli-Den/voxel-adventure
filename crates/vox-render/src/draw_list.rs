//! The chunk draws of one frame (decision 0018, point 3): one command and one entry (origin and
//! cell size) per visible quad range, the shared index buffer the commands index, and the choice
//! between one multi-draw indirect call and a loop of direct draws. The water draws follow the
//! opaque ones in the same list, sorted far to near (decision 0020, point 5), and the shadow
//! pass's draws follow the water ones when a shader pack has a shadow stage (decision 0021,
//! point 6), counted in [`MAX_DRAWS`] too.
//!
//! Every draw reads the same pattern of indices, `4q + {0, 1, 2, 0, 2, 3}` from index 0, and
//! moves it onto its quads with `vertexOffset` = 4 x its first quad in the mesh pool, so
//! `gl_VertexIndex >> 2` is the quad and `& 3` the corner. `instanceCount` is 1 and
//! `firstInstance` the draw's number, which the vertex shader reads back as `gl_InstanceIndex`
//! to find the draw's entry. The same commands serve both submission paths.
//!
//! Pure logic and byte packing with no graphics API, so it is unit tested.

use vox_world::{CHUNK_VOLUME, Face, INDICES_PER_QUAD, VERTICES_PER_QUAD};

use crate::chunk_push::write_floats;
use crate::face_culling::{MAX_DRAWS_PER_MESH, QuadRange};
use crate::interface::chunk::{VEC4_FLOATS, VEC4_SIZE};
use crate::pool_allocator::MESH_POOL_QUADS;

/// Most meshes the renderer holds at once; `set_tile_mesh` refuses a new tile beyond it. The
/// maximum settings hold about 2,800 (`docs/benchmarks.md`, LOD streaming).
pub(crate) const MAX_MESHES: usize = 8_192;

/// Water draws of one mesh: its water quads in one range, drawn whole (decision 0020, point 5).
pub(crate) const WATER_DRAWS_PER_MESH: usize = 1;

/// Shadow draws of one mesh: all its opaque quads in one range, while a shader pack's shadow
/// stage runs (decision 0021, point 6).
pub(crate) const SHADOW_DRAWS_PER_MESH: usize = 1;

/// Most draws of one frame: every mesh with its most opaque draws, its water draw and its
/// shadow draw, so the list never fills.
pub(crate) const MAX_DRAWS: usize =
    MAX_MESHES * (MAX_DRAWS_PER_MESH + WATER_DRAWS_PER_MESH + SHADOW_DRAWS_PER_MESH);

/// Most quads one mesh may have: a checkerboard chunk, half its blocks solid, each showing all
/// six faces. The shared index buffer covers this many quads.
pub(crate) const MAX_MESH_QUADS: u32 = (CHUNK_VOLUME / 2 * Face::COUNT) as u32;

/// Draws one `vkCmdDrawIndexedIndirect` call may take on any device that has
/// `multiDrawIndirect` (the guaranteed `maxDrawIndirectCount`).
const GUARANTEED_MAX_DRAW_INDIRECT_COUNT: usize = u16::MAX as usize;

/// Indices the GPU must be able to read: Vulkan 1.0 guarantees `maxDrawIndexedIndexValue` of
/// `2^24 - 1`.
const GUARANTEED_MAX_INDEX_VALUE: u32 = (1 << 24) - 1;

/// The corners of one quad's two counter-clockwise triangles, in the order of
/// `vox_world::Face::corners` (the old mesher's indices).
const QUAD_PATTERN: [u32; INDICES_PER_QUAD] = [0, 1, 2, 0, 2, 3];

/// Bytes of one `u32`.
const U32_BYTES: usize = size_of::<u32>();

/// 32-bit fields of `VkDrawIndexedIndirectCommand`: `indexCount`, `instanceCount`,
/// `firstIndex`, `vertexOffset`, `firstInstance`.
const DRAW_COMMAND_WORDS: usize = 5;

/// Bytes of one command: `VkDrawIndexedIndirectCommand`.
pub(crate) const DRAW_COMMAND_BYTES: usize = DRAW_COMMAND_WORDS * U32_BYTES;

/// `instanceCount` of every command: one instance, whose index numbers the draw.
pub(crate) const INSTANCE_COUNT: u32 = 1;

/// `firstIndex` of every command: each draw reads the shared index pattern from its start and
/// moves it onto its quads with `vertexOffset`.
pub(crate) const FIRST_INDEX: u32 = 0;

/// `vec4`s of one draw's entry in the storage buffer: the origin, then the cell size.
const DRAW_ENTRY_VEC4S: usize = 2;

/// Floats of one draw's entry.
const DRAW_ENTRY_FLOATS: usize = DRAW_ENTRY_VEC4S * VEC4_FLOATS as usize;

/// Bytes of one draw's entry: `struct Draw { vec4 origin; vec4 cell; }`, whose std430 stride is
/// its size.
pub(crate) const DRAW_ENTRY_BYTES: usize = DRAW_ENTRY_VEC4S * VEC4_SIZE as usize;

const _: () = assert!(MAX_DRAWS <= GUARANTEED_MAX_DRAW_INDIRECT_COUNT);
const _: () = assert!(MAX_MESH_QUADS * VERTICES_PER_QUAD as u32 <= GUARANTEED_MAX_INDEX_VALUE);
// Every `vertexOffset` fits the signed field.
const _: () = assert!(MESH_POOL_QUADS as u64 * VERTICES_PER_QUAD as u64 <= i32::MAX as u64);

/// One draw, the fields of `VkDrawIndexedIndirectCommand` that vary (`instanceCount` is
/// [`INSTANCE_COUNT`], `firstIndex` [`FIRST_INDEX`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DrawCommand {
    /// Six per quad drawn.
    pub(crate) index_count: u32,
    /// Four times the first quad drawn, counted in the mesh pool.
    pub(crate) vertex_offset: i32,
    /// The draw's number: where its entry lies in the frame's entries.
    pub(crate) first_instance: u32,
}

impl DrawCommand {
    /// The command as `VkDrawIndexedIndirectCommand` bytes, little-endian: `indexCount`,
    /// `instanceCount`, `firstIndex`, `vertexOffset`, `firstInstance`.
    fn bytes(self) -> [u8; DRAW_COMMAND_BYTES] {
        let words: [u32; DRAW_COMMAND_WORDS] = [
            self.index_count,
            INSTANCE_COUNT,
            FIRST_INDEX,
            u32::from_le_bytes(self.vertex_offset.to_le_bytes()),
            self.first_instance,
        ];
        let mut bytes = [0; DRAW_COMMAND_BYTES];
        for (chunk, word) in bytes.chunks_exact_mut(U32_BYTES).zip(words) {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        bytes
    }
}

/// A water draw waiting for [`DrawList::append_water`]: the arguments of [`DrawList::push`]
/// and the key it is sorted by.
#[derive(Clone, Copy, Debug)]
struct WaterDraw {
    /// The squared distance from the camera to the centre of the mesh's box.
    distance_squared: f32,
    first_quad: u32,
    range: QuadRange,
    origin: [f32; 3],
    cell: [f32; 3],
}

/// The draws of one frame, in drawing order: the opaque draws, then the water draws far to
/// near (decision 0020, point 5). Its vectors are reserved for [`MAX_DRAWS`] once, so building
/// a frame never allocates.
#[derive(Debug)]
pub(crate) struct DrawList {
    commands: Vec<DrawCommand>,
    /// Per draw: the tile's origin relative to the camera (`w` 0), then its cell size per axis
    /// in blocks (`w` 0), the layout of [`DRAW_ENTRY_BYTES`].
    entries: Vec<[f32; DRAW_ENTRY_FLOATS]>,
    /// Water draws collected while the opaque ones are listed, appended sorted at the end.
    water: Vec<WaterDraw>,
    /// Where the water commands start in `commands`; set by [`Self::append_water`].
    water_start: usize,
    /// Where the shadow commands start in `commands`, right after the water ones; set by
    /// [`Self::append_water`]. Every draw pushed after that call is a shadow draw.
    shadow_start: usize,
}

impl DrawList {
    /// An empty list with room for [`MAX_DRAWS`] draws.
    pub(crate) fn new() -> Self {
        Self {
            commands: Vec::with_capacity(MAX_DRAWS),
            entries: Vec::with_capacity(MAX_DRAWS),
            water: Vec::with_capacity(MAX_MESHES * WATER_DRAWS_PER_MESH),
            water_start: 0,
            shadow_start: 0,
        }
    }

    /// Forgets the previous frame's draws, keeping the memory.
    pub(crate) fn clear(&mut self) {
        self.commands.clear();
        self.entries.clear();
        self.water.clear();
        self.water_start = 0;
        self.shadow_start = 0;
    }

    /// Collects the water draw of `range` of a mesh, the arguments as for [`Self::push`], whose
    /// box centre lies `distance_squared` (squared blocks) from the camera. Listed by
    /// [`Self::append_water`] after every opaque draw.
    // HOT PATH: runs for every mesh with water in view every frame; one push into reserved
    // space.
    pub(crate) fn push_water(
        &mut self,
        first_quad: u32,
        range: QuadRange,
        origin: [f32; 3],
        cell: [f32; 3],
        distance_squared: f32,
    ) {
        if self.water.len() < self.water.capacity() {
            self.water.push(WaterDraw {
                distance_squared,
                first_quad,
                range,
                origin,
                cell,
            });
        }
    }

    /// Lists the collected water draws after the opaque ones, far to near, so each blends over
    /// the water behind it. Call once per frame, after the last opaque [`Self::push`]; draws
    /// pushed afterwards are the shadow pass's ([`Self::shadow_commands`]).
    // HOT PATH: once per frame; an in-place sort of at most `MAX_MESHES` small structs (no
    // allocation, unlike the stable sort) and the pushes.
    pub(crate) fn append_water(&mut self) {
        self.water_start = self.commands.len();
        // `total_cmp` orders NaN (a broken camera) too, so the sort never panics.
        self.water
            .sort_unstable_by(|a, b| b.distance_squared.total_cmp(&a.distance_squared));
        for index in 0..self.water.len() {
            let draw = self.water[index];
            self.push(draw.first_quad, draw.range, draw.origin, draw.cell);
        }
        self.shadow_start = self.commands.len();
    }

    /// The opaque commands: those before the water ones.
    pub(crate) fn opaque_commands(&self) -> &[DrawCommand] {
        &self.commands[..self.water_start]
    }

    /// The water commands, far to near, and the index of the first one in [`Self::commands`].
    pub(crate) fn water_commands(&self) -> (usize, &[DrawCommand]) {
        let water = &self.commands[self.water_start..self.shadow_start];
        (self.water_start, water)
    }

    /// The shadow pass's commands, pushed after [`Self::append_water`], and the index of the
    /// first one in [`Self::commands`].
    pub(crate) fn shadow_commands(&self) -> (usize, &[DrawCommand]) {
        (self.shadow_start, &self.commands[self.shadow_start..])
    }

    /// Adds the draw of `range` of a mesh whose quads start at `first_quad` in the pool,
    /// placed at `origin` (relative to the camera) with cells of `cell` blocks per axis. Ignored
    /// once [`MAX_DRAWS`] draws are listed, which the mesh cap rules out: every mesh fits with
    /// its opaque, water and shadow draws.
    // HOT PATH: runs for every draw every frame; two pushes into reserved space.
    pub(crate) fn push(
        &mut self,
        first_quad: u32,
        range: QuadRange,
        origin: [f32; 3],
        cell: [f32; 3],
    ) {
        if self.commands.len() == MAX_DRAWS {
            return;
        }
        let quad = first_quad + range.first;
        let ([x, y, z], [cx, cy, cz]) = (origin, cell);
        self.commands.push(DrawCommand {
            index_count: range.count * INDICES_PER_QUAD as u32,
            // Lossless: the pool's quads times four fit `i32` (checked above).
            vertex_offset: (quad * VERTICES_PER_QUAD as u32) as i32,
            // Lossless: below `MAX_DRAWS`.
            first_instance: self.commands.len() as u32,
        });
        self.entries.push([x, y, z, 0.0, cx, cy, cz, 0.0]);
    }

    /// The commands, in drawing order.
    pub(crate) fn commands(&self) -> &[DrawCommand] {
        &self.commands
    }

    /// Writes every command into `out`, [`DRAW_COMMAND_BYTES`] each, as far as both reach.
    // HOT PATH: once per frame, a linear write.
    pub(crate) fn write_commands(&self, out: &mut [u8]) {
        for (chunk, command) in out.chunks_exact_mut(DRAW_COMMAND_BYTES).zip(&self.commands) {
            chunk.copy_from_slice(&command.bytes());
        }
    }

    /// Writes every entry into `out`, [`DRAW_ENTRY_BYTES`] each, as far as both reach.
    // HOT PATH: once per frame, a linear write.
    pub(crate) fn write_entries(&self, out: &mut [u8]) {
        for (chunk, entry) in out.chunks_exact_mut(DRAW_ENTRY_BYTES).zip(&self.entries) {
            write_floats(chunk, *entry);
        }
    }
}

/// The shared index buffer for meshes of up to `quads` quads: the pattern of each quad, moved
/// on by four vertices per quad, as little-endian `u32`.
pub(crate) fn quad_index_bytes(quads: u32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(quads as usize * INDICES_PER_QUAD * U32_BYTES);
    for quad in 0..quads {
        let base = quad * VERTICES_PER_QUAD as u32;
        for corner in QUAD_PATTERN {
            bytes.extend_from_slice(&(base + corner).to_le_bytes());
        }
    }
    bytes
}

/// How a frame's commands reach the GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrawPath {
    /// One `vkCmdDrawIndexedIndirect` with every command.
    MultiDrawIndirect,
    /// One `vkCmdDrawIndexed` per command: needs no optional feature, because direct draws
    /// honour `firstInstance` in Vulkan 1.0.
    DirectLoop,
}

/// The path a device with these optional features takes: one indirect call needs both
/// `multiDrawIndirect` (a draw count above 1) and `drawIndirectFirstInstance` (indirect
/// commands with a `firstInstance` other than 0).
pub(crate) fn draw_path(multi_draw_indirect: bool, draw_indirect_first_instance: bool) -> DrawPath {
    if multi_draw_indirect && draw_indirect_first_instance {
        DrawPath::MultiDrawIndirect
    } else {
        DrawPath::DirectLoop
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(bytes: &[u8], index: usize) -> u32 {
        let start = index * U32_BYTES;
        u32::from_le_bytes(bytes[start..start + U32_BYTES].try_into().unwrap())
    }

    #[test]
    fn caps_follow_the_decision() {
        // Three opaque draws, one water draw (decision 0020) and one shadow draw (decision
        // 0021) per mesh.
        assert_eq!(MAX_DRAWS, 40_960);
        assert_eq!(MAX_MESH_QUADS, 98_304);
        // 52 bytes per draw, 32 of them the entry (decision 0019, (b) 5).
        assert_eq!(DRAW_ENTRY_BYTES, 32);
        assert_eq!(MAX_DRAWS * DRAW_ENTRY_BYTES, 1_310_720);
        assert_eq!(
            MAX_DRAWS * (DRAW_COMMAND_BYTES + DRAW_ENTRY_BYTES),
            2_129_920
        );
    }

    /// One water quad of a mesh whose quads start at `first_quad`, at `distance_squared`.
    fn push_water(list: &mut DrawList, first_quad: u32, distance_squared: f32) {
        let range = QuadRange { first: 2, count: 1 };
        list.push_water(first_quad, range, [0.0; 3], [1.0; 3], distance_squared);
    }

    #[test]
    fn water_draws_follow_the_opaque_ones_far_to_near() {
        let mut list = DrawList::new();
        let opaque = QuadRange { first: 0, count: 2 };
        list.push(0, opaque, [0.0; 3], [1.0; 3]);
        push_water(&mut list, 100, 4.0);
        list.push(100, opaque, [0.0; 3], [1.0; 3]);
        push_water(&mut list, 200, 900.0);
        push_water(&mut list, 300, f32::NAN);
        push_water(&mut list, 400, 25.0);
        list.append_water();
        assert_eq!(list.opaque_commands().len(), 2);
        let (start, water) = list.water_commands();
        assert_eq!(start, 2);
        let pool_quads: Vec<i32> = water.iter().map(|c| c.vertex_offset / 4 - 2).collect();
        // A NaN distance (a broken camera) sorts first instead of panicking.
        assert_eq!(pool_quads, [300, 200, 400, 100]);
        // Every draw still finds its own entry.
        let instances: Vec<u32> = list.commands().iter().map(|c| c.first_instance).collect();
        assert_eq!(instances, [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn shadow_draws_follow_the_water_and_are_not_water() {
        let mut list = DrawList::new();
        list.push(0, QuadRange { first: 0, count: 1 }, [0.0; 3], [1.0; 3]);
        push_water(&mut list, 10, 4.0);
        list.append_water();
        list.push(20, QuadRange { first: 0, count: 2 }, [0.0; 3], [1.0; 3]);
        let (water_start, water) = list.water_commands();
        assert_eq!((water_start, water.len()), (1, 1));
        let (shadow_start, shadow) = list.shadow_commands();
        assert_eq!((shadow_start, shadow.len()), (2, 1));
        assert_eq!(shadow[0].vertex_offset, 80);
        list.clear();
        list.append_water();
        assert!(list.shadow_commands().1.is_empty());
    }

    #[test]
    fn a_frame_without_water_has_no_water_commands() {
        let mut list = DrawList::new();
        list.push(0, QuadRange { first: 0, count: 1 }, [0.0; 3], [1.0; 3]);
        list.append_water();
        assert_eq!(list.opaque_commands().len(), 1);
        assert_eq!(list.water_commands(), (1, &[][..]));
        list.clear();
        push_water(&mut list, 0, 1.0);
        list.append_water();
        assert!(list.opaque_commands().is_empty());
        assert_eq!(list.water_commands().1.len(), 1);
    }

    #[test]
    fn every_mesh_fits_with_its_opaque_water_and_shadow_draws() {
        let mut list = DrawList::new();
        let range = QuadRange { first: 0, count: 1 };
        for _ in 0..MAX_MESHES {
            for _ in 0..MAX_DRAWS_PER_MESH {
                list.push(0, range, [0.0; 3], [1.0; 3]);
            }
            push_water(&mut list, 0, 1.0);
        }
        list.append_water();
        for _ in 0..MAX_MESHES * SHADOW_DRAWS_PER_MESH {
            list.push(0, range, [0.0; 3], [1.0; 3]);
        }
        assert_eq!(list.commands().len(), MAX_DRAWS);
        assert_eq!(list.water_commands().1.len(), MAX_MESHES);
        assert_eq!(list.shadow_commands().1.len(), MAX_MESHES);
    }

    #[test]
    fn the_index_buffer_repeats_two_triangles_per_quad() {
        let bytes = quad_index_bytes(2);
        let indices: Vec<u32> = (0..12).map(|i| word(&bytes, i)).collect();
        assert_eq!(indices, [0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7]);
        let full = quad_index_bytes(MAX_MESH_QUADS);
        assert_eq!(full.len(), 98_304 * 24); // 2.25 MiB
        let last = word(&full, full.len() / U32_BYTES - 1);
        assert_eq!(last, MAX_MESH_QUADS * 4 - 1);
    }

    #[test]
    fn a_draw_moves_the_pattern_onto_its_quads_and_numbers_itself() {
        let mut list = DrawList::new();
        let range = QuadRange { first: 3, count: 5 };
        list.push(
            64,
            QuadRange { first: 0, count: 1 },
            [1.0, 2.0, 3.0],
            [1.0; 3],
        );
        list.push(128, range, [-4.0, 0.5, 8.0], [4.0, 2.0, 4.0]);
        assert_eq!(
            list.commands()[1],
            DrawCommand {
                index_count: 30,
                vertex_offset: (128 + 3) * 4,
                first_instance: 1,
            }
        );
        let mut commands = vec![0; 2 * DRAW_COMMAND_BYTES];
        list.write_commands(&mut commands);
        let second: Vec<u32> = (5..10).map(|i| word(&commands, i)).collect();
        assert_eq!(second, [30, 1, 0, 131 * 4, 1]);
        let mut entries = vec![0; 2 * DRAW_ENTRY_BYTES];
        list.write_entries(&mut entries);
        let second: Vec<f32> = (8..16).map(|i| f32::from_bits(word(&entries, i))).collect();
        assert_eq!(second, [-4.0, 0.5, 8.0, 0.0, 4.0, 2.0, 4.0, 0.0]);
    }

    #[test]
    fn clearing_keeps_the_room_and_restarts_the_numbers() {
        let mut list = DrawList::new();
        list.push(0, QuadRange { first: 0, count: 1 }, [0.0; 3], [1.0; 3]);
        list.clear();
        assert!(list.commands().is_empty());
        list.push(32, QuadRange { first: 0, count: 2 }, [0.0; 3], [1.0; 3]);
        assert_eq!(list.commands()[0].first_instance, 0);
        assert!(list.commands.capacity() >= MAX_DRAWS);
    }

    #[test]
    fn a_full_list_ignores_more_draws() {
        let mut list = DrawList::new();
        for _ in 0..=MAX_DRAWS {
            list.push(0, QuadRange { first: 0, count: 1 }, [0.0; 3], [1.0; 3]);
        }
        assert_eq!(list.commands().len(), MAX_DRAWS);
    }

    #[test]
    fn one_indirect_call_needs_both_features() {
        assert_eq!(draw_path(true, true), DrawPath::MultiDrawIndirect);
        assert_eq!(draw_path(true, false), DrawPath::DirectLoop);
        assert_eq!(draw_path(false, true), DrawPath::DirectLoop);
        assert_eq!(draw_path(false, false), DrawPath::DirectLoop);
    }
}
