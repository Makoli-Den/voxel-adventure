//! Greedy chunk mesher: turns a [`Chunk`] into vertices and indices.
//!
//! Only faces that can be seen are generated (see `docs/performance-notes.md`,
//! item 2): a face is visible when its block is solid and the neighbour on that
//! side is air. On the chunk border the neighbour lives in the next chunk, which the
//! caller passes as [`Neighbours`]; a missing chunk counts as air.
//!
//! Visible faces are then merged (item 8): neighbouring faces of the same block and
//! the same direction in one plane become one rectangle, so a flat top of 100 blocks
//! costs one quad, not 100. The GPU cost is proportional to the triangles, so fewer
//! quads is a direct gain. The output is plain data, so it has no dependency on any
//! graphics API.

use crate::block::BlockId;
use crate::chunk::{
    AXIS_STRIDES, AXIS_X, AXIS_Y, AXIS_Z, CHUNK_SIZE, CHUNK_VOLUME, Chunk, LocalPos,
};
use crate::quad::{ChunkQuad, MAX_WATER_DEPTH};
use crate::registry::{FaceTextures, TextureLayer};
use crate::world::Neighbours;
use std::ops::Range;

/// Corners of one quad: every face of a block is a square.
pub const VERTICES_PER_QUAD: usize = 4;

/// Indices of one quad: two triangles of three indices each.
pub const INDICES_PER_QUAD: usize = 6;

/// One of the six directions a block face can look in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Face {
    /// Towards +X.
    PosX,
    /// Towards -X.
    NegX,
    /// Towards +Y.
    PosY,
    /// Towards -Y.
    NegY,
    /// Towards +Z.
    PosZ,
    /// Towards -Z.
    NegZ,
}

impl Face {
    /// Number of faces, the number of sides of a cube. The length of [`Face::ALL`] is
    /// tied to it, so the two cannot drift apart.
    pub const COUNT: usize = 6;

    /// All faces, ordered by [`Face::index`].
    pub const ALL: [Face; Face::COUNT] = [
        Face::PosX,
        Face::NegX,
        Face::PosY,
        Face::NegY,
        Face::PosZ,
        Face::NegZ,
    ];

    /// Stable index in `0..6`, stored in vertices so shaders can pick a normal or shade.
    pub const fn index(self) -> u8 {
        self as u8
    }

    /// Unit offset to the neighbouring block this face looks at.
    pub const fn offset(self) -> [i8; 3] {
        match self {
            Face::PosX => [1, 0, 0],
            Face::NegX => [-1, 0, 0],
            Face::PosY => [0, 1, 0],
            Face::NegY => [0, -1, 0],
            Face::PosZ => [0, 0, 1],
            Face::NegZ => [0, 0, -1],
        }
    }

    /// Axes of the plane of this face: `[normal, u, v]`, each 0 for X, 1 for Y, 2 for Z.
    ///
    /// `normal` is the axis of [`Face::offset`]; `u` and `v` are the two axes a
    /// merged rectangle grows along. `u` is the one that lies closer together in the
    /// chunk's block array (see [`AXIS_STRIDES`]), so the inner loop of the mask fill
    /// reads memory in short steps; the order does not change the winding of a quad.
    pub(crate) const fn axes(self) -> [usize; 3] {
        match self {
            Face::PosX | Face::NegX => [AXIS_X, AXIS_Z, AXIS_Y],
            Face::PosY | Face::NegY => [AXIS_Y, AXIS_X, AXIS_Z],
            Face::PosZ | Face::NegZ => [AXIS_Z, AXIS_X, AXIS_Y],
        }
    }

    /// Quad corners relative to the block origin, counter-clockwise seen from outside.
    ///
    /// Every face uses the same winding, so the cross product of the first two
    /// edges always points along [`Face::offset`]. A merged quad stretches these unit
    /// corners along its two tangent axes, which keeps the winding.
    pub(crate) const fn corners(self) -> [[u8; 3]; VERTICES_PER_QUAD] {
        match self {
            Face::PosX => [[1, 0, 0], [1, 1, 0], [1, 1, 1], [1, 0, 1]],
            Face::NegX => [[0, 0, 0], [0, 0, 1], [0, 1, 1], [0, 1, 0]],
            Face::PosY => [[0, 1, 0], [0, 1, 1], [1, 1, 1], [1, 1, 0]],
            Face::NegY => [[0, 0, 0], [1, 0, 0], [1, 0, 1], [0, 0, 1]],
            Face::PosZ => [[0, 0, 1], [1, 0, 1], [1, 1, 1], [0, 1, 1]],
            Face::NegZ => [[0, 0, 0], [0, 1, 0], [1, 1, 0], [1, 0, 0]],
        }
    }
}

/// A compact mesh vertex.
///
/// Layout is `#[repr(C)]`: `position` (3 bytes), `face` (1 byte), `texture` (2 bytes),
/// 6 bytes in total with alignment 2 and no padding. Positions are in blocks inside
/// the chunk; the value 32 occurs on the far edge and still fits a `u8`. Small
/// vertices cut memory and bandwidth, and the GPU can unpack them cheaply.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkVertex {
    /// Corner position inside the chunk, each coordinate in `0..=32`.
    pub position: [u8; 3],
    /// Face direction, see [`Face::index`].
    pub face: u8,
    /// Layer of the block texture array this face is drawn with. Looked up once per quad
    /// from the block and the face, so the vertex carries no block id.
    pub texture: TextureLayer,
}

/// Mesh of one chunk: vertices and `u32` triangle indices into them.
///
/// The vectors are public plain data; every quad is [`VERTICES_PER_QUAD`] vertices and
/// [`INDICES_PER_QUAD`] indices.
///
/// The greedy mesher emits the quads grouped by direction in [`Face::ALL`] order: the
/// vertices and the indices of all quads of the first face come first, then those of the
/// second, and so on. The quads of one direction are therefore one contiguous range of the
/// index buffer ([`ChunkMesh::face_index_range`]), so a renderer can skip the directions
/// that point away from the camera with one ranged draw each. The vertices are grouped
/// the same way, not only the indices, because the mesher already walks the faces in this
/// order: grouping costs nothing, and the indices keep pointing into the whole vertex
/// buffer, so a ranged draw needs no base vertex. The reference mesher of the tests
/// emits in block order and does not group.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChunkMesh {
    /// Quad corners, four per quad (merged rectangle of faces).
    pub vertices: Vec<ChunkVertex>,
    /// Triangle list, six indices per quad.
    pub indices: Vec<u32>,
    /// Quads per direction, in [`Face::ALL`] order. The entries sum to
    /// [`ChunkMesh::quad_count`]. Filled by the mesher; a mesh built by hand must fill
    /// it consistently with `indices`, or [`ChunkMesh::face_index_range`] is wrong.
    pub face_quads: [u32; Face::COUNT],
    /// The faces of translucent blocks (water), already packed, with their water depth (see
    /// [`ChunkQuad::water_depth`]). Not part of `vertices`, `indices` or `face_quads`: the
    /// renderer draws them after the opaque quads, in the same pool range (decision 0020).
    /// Ordered by face like the opaque quads; empty when the table has no translucent block
    /// or none is exposed to air.
    pub water: Vec<ChunkQuad>,
}

impl ChunkMesh {
    /// Number of opaque quads (merged rectangles of visible faces) in the mesh, water not
    /// included: see [`ChunkMesh::water`].
    pub fn quad_count(&self) -> usize {
        self.indices.len() / INDICES_PER_QUAD
    }

    /// Whether the mesh has nothing to draw: no opaque quad and no water quad.
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty() && self.water.is_empty()
    }

    /// The part of [`ChunkMesh::indices`] that holds the quads looking along `face`.
    ///
    /// The ranges of the six faces follow each other in [`Face::ALL`] order, do not
    /// overlap and together cover all indices. A face without quads gives an empty range.
    /// Only meshes from the greedy mesher are grouped this way.
    ///
    /// # Example
    ///
    /// ```
    /// use vox_world::{BlockId, Chunk, Face, FaceTextures, LocalPos, build_mesh};
    ///
    /// let mut chunk = Chunk::new();
    /// if let Some(pos) = LocalPos::new(1, 1, 1) {
    ///     chunk.set(pos, BlockId(1));
    /// }
    /// let mesh = build_mesh(&chunk, &FaceTextures::default());
    /// assert_eq!(mesh.face_index_range(Face::PosX), 0..6);
    /// assert_eq!(mesh.face_index_range(Face::NegX), 6..12);
    /// ```
    pub fn face_index_range(&self, face: Face) -> Range<u32> {
        debug_assert_eq!(
            self.face_quads.iter().sum::<u32>() as usize,
            self.quad_count(),
            "face_quads must be filled to match the indices"
        );
        let face_index = usize::from(face.index());
        let quads_before: u32 = self.face_quads[..face_index].iter().sum();
        let start = quads_before * INDICES_PER_QUAD as u32;
        start..start + self.face_quads[face_index] * INDICES_PER_QUAD as u32
    }

    /// The mesh as packed quads (8 bytes each), in the same order as the quads of `vertices`,
    /// so [`ChunkMesh::face_quads`] groups them too. Appends to `out`.
    ///
    /// Derived from the vertices of the quads, so it costs nothing in the mesher; it is
    /// the packed output of decision 0018 until the renderer takes over the mesh format.
    pub fn pack_quads_into(&self, out: &mut Vec<ChunkQuad>) {
        out.reserve(self.quad_count());
        for quad in self.vertices.chunks_exact(VERTICES_PER_QUAD) {
            let face = Face::ALL[usize::from(quad[0].face)];
            let [normal, u_axis, v_axis] = face.axes();
            let lowest: [u8; 3] = std::array::from_fn(|axis| {
                quad.iter()
                    .map(|vertex| vertex.position[axis])
                    .min()
                    .unwrap_or(0)
            });
            let highest: [u8; 3] = std::array::from_fn(|axis| {
                quad.iter()
                    .map(|vertex| vertex.position[axis])
                    .max()
                    .unwrap_or(0)
            });
            let mut cell = lowest;
            // A positive face lies on the upper side of its cell, see `ChunkQuad`.
            if face.offset()[normal] > 0 {
                cell[normal] -= 1;
            }
            out.push(ChunkQuad::new(
                cell,
                highest[u_axis] - lowest[u_axis],
                highest[v_axis] - lowest[v_axis],
                face,
                quad[0].texture,
            ));
        }
    }

    /// The packed quads of the mesh, see [`ChunkMesh::pack_quads_into`].
    pub fn pack_quads(&self) -> Vec<ChunkQuad> {
        let mut quads = Vec::new();
        self.pack_quads_into(&mut quads);
        quads
    }
}

/// Builds the mesh of a chunk, skipping every face hidden by a solid neighbour and
/// merging neighbouring visible faces of the same block and direction into one quad.
///
/// Neighbours outside the chunk count as air, so faces on the chunk border are always
/// emitted. Use [`build_mesh_with_neighbours_into`] to look into neighbouring chunks.
///
/// # Example
///
/// ```
/// use vox_world::{BlockId, Chunk, FaceTextures, LocalPos, build_mesh};
///
/// let mut chunk = Chunk::new();
/// if let Some(pos) = LocalPos::new(1, 1, 1) {
///     chunk.set(pos, BlockId(1));
/// }
/// let textures = FaceTextures::default();
/// assert_eq!(build_mesh(&chunk, &textures).indices.len(), 36);
/// ```
pub fn build_mesh(chunk: &Chunk, textures: &FaceTextures) -> ChunkMesh {
    let mut mesh = ChunkMesh::default();
    build_mesh_into(chunk, textures, &mut mesh);
    mesh
}

/// Builds the mesh of a chunk into an existing mesh, replacing its contents.
///
/// The result equals [`build_mesh`]. The vectors are cleared, not dropped, so their
/// capacity is kept between calls: a worker that meshes many chunks stops
/// allocating once the buffers have grown to the size of a typical mesh.
///
/// # Example
///
/// ```
/// use vox_world::{BlockId, Chunk, ChunkMesh, FaceTextures, LocalPos, build_mesh_into};
///
/// let mut chunk = Chunk::new();
/// if let Some(pos) = LocalPos::new(1, 1, 1) {
///     chunk.set(pos, BlockId(1));
/// }
/// let textures = FaceTextures::default();
/// let mut mesh = ChunkMesh::default();
/// build_mesh_into(&chunk, &textures, &mut mesh);
/// build_mesh_into(&chunk, &textures, &mut mesh);
/// assert_eq!(mesh.indices.len(), 36);
/// ```
pub fn build_mesh_into(chunk: &Chunk, textures: &FaceTextures, mesh: &mut ChunkMesh) {
    build_mesh_with_neighbours_into(chunk, &Neighbours::none(), textures, mesh);
}

/// Builds the mesh of a chunk like [`build_mesh_into`], but looks into the neighbouring
/// chunks: a face on the chunk border is emitted only if the block it touches in the
/// neighbouring chunk is air. A missing neighbour counts as air, so the faces on the edge
/// of the loaded area are drawn.
///
/// A mesh built while a neighbour was missing is out of date once that neighbour
/// appears; the caller has to mesh the chunk again.
///
/// # Example
///
/// ```
/// use vox_world::{BlockId, Chunk, ChunkMesh, FaceTextures, LocalPos, Neighbours};
/// use vox_world::build_mesh_with_neighbours_into;
///
/// let mut chunk = Chunk::new();
/// let mut wall = Chunk::new();
/// if let (Some(a), Some(b)) = (LocalPos::new(0, 5, 5), LocalPos::new(31, 5, 5)) {
///     chunk.set(a, BlockId(1));
///     wall.set(b, BlockId(1));
/// }
/// // `wall` lies on the -X side of `chunk`, the index of `Face::NegX` is 1.
/// let neighbours = Neighbours::new([None, Some(&wall), None, None, None, None]);
/// let textures = FaceTextures::default();
/// let mut mesh = ChunkMesh::default();
/// build_mesh_with_neighbours_into(&chunk, &neighbours, &textures, &mut mesh);
/// assert_eq!(mesh.indices.len(), 30); // five faces, the one towards the wall is hidden
/// ```
pub fn build_mesh_with_neighbours_into(
    chunk: &Chunk,
    neighbours: &Neighbours<'_>,
    textures: &FaceTextures,
    mesh: &mut ChunkMesh,
) {
    let rules = Rules {
        textures,
        tile: false,
    };
    build_mesh_with_rules_into(chunk, neighbours, &rules, mesh);
}

/// How the mesher sees blocks: which faces are shown depends on whether a block is
/// translucent (decision 0020).
#[derive(Clone, Copy)]
pub(crate) struct Rules<'a> {
    /// The layers of the faces and the translucent flags.
    pub(crate) textures: &'a FaceTextures,
    /// Meshing a far tile alone: only the water top is kept (two tiles would both draw the
    /// side faces at their shared edge) and a column that reaches the bottom of the tile is
    /// "deep", because the layer under it is a solid stand-in, not the real sea bed.
    pub(crate) tile: bool,
}

impl Rules<'_> {
    /// Whether `block` is meshed into the water stream.
    #[inline(always)]
    fn is_translucent(&self, block: BlockId) -> bool {
        self.textures.is_translucent(block)
    }

    /// Whether a face of the non-air `block` is shown towards `other`, the block it looks at.
    /// Air shows every face. An opaque face also shows towards a translucent block (the bed
    /// under water); a translucent face shows only towards air.
    #[inline(always)]
    fn shows(&self, block: BlockId, other: BlockId) -> bool {
        other.is_air()
            || (other != block && !self.is_translucent(block) && self.is_translucent(other))
    }

    /// The same for a block that is not loaded. It counts as air for opaque faces and for
    /// the water top, but hides translucent side and bottom faces, so the edge of the loaded
    /// area draws no water wall.
    fn shows_towards_missing(&self, block: BlockId, face: Face) -> bool {
        face == Face::PosY || !self.is_translucent(block)
    }
}

/// [`build_mesh_with_neighbours_into`] with the block rules given.
pub(crate) fn build_mesh_with_rules_into(
    chunk: &Chunk,
    neighbours: &Neighbours<'_>,
    rules: &Rules<'_>,
    mesh: &mut ChunkMesh,
) {
    // HOT PATH: runs for every chunk that is generated or edited. For each of the six
    // directions it sweeps the 32 slices across the chunk, and for each slice it first
    // writes the visible block ids into one flat 32x32 mask (a stack array reused for
    // every slice, so nothing is allocated), then cuts rectangles out of the mask.
    // Working on a flat mask keeps the merge a few comparisons per cell. The output
    // vectors keep their capacity between calls. A face whose neighbour is inside the
    // chunk (almost all of them) takes the cheap in-chunk test; only a border face goes
    // through `neighbours`. One cheap pass first records which slices hold any solid block:
    // an empty (sky) chunk, the most common kind, ends there, and a sparse chunk skips the
    // slices without blocks, because a face needs a solid block in its own slice. The
    // outer loop is over the faces, which is what groups the quads by direction in the
    // output (see `ChunkMesh`); the size of the index buffer before and after a face gives its quad count.
    mesh.vertices.clear();
    mesh.indices.clear();
    mesh.face_quads = [0; Face::COUNT];
    mesh.water.clear();
    let solid = solid_slices(chunk);
    if solid.iter().all(|&bits| bits == 0) {
        return;
    }
    let mut mask = [BlockId::AIR; MASK_CELLS];
    let mut water_mask = [NO_WATER; MASK_CELLS];
    for face in Face::ALL {
        let indices_before = mesh.indices.len();
        let solid_along_normal = solid[face.axes()[0]];
        for slice in 0..CHUNK_SIZE {
            if solid_along_normal & (1 << slice) == 0 {
                continue;
            }
            let seen = fill_mask(chunk, neighbours, rules, face, slice, &mut mask);
            if seen.water {
                // The water cells leave the mask for their own, which also holds the depth, so
                // only cells of the same depth merge.
                split_water(
                    chunk,
                    neighbours,
                    rules,
                    face,
                    slice,
                    &mut mask,
                    &mut water_mask,
                );
                emit_water(mesh, &mut water_mask, rules.textures, face, slice);
            }
            if seen.opaque {
                emit_rectangles(mesh, &mut mask, rules.textures, face, slice);
            }
        }
        // The cast cannot truncate: a face has at most `CHUNK_VOLUME` quads.
        mesh.face_quads[usize::from(face.index())] =
            ((mesh.indices.len() - indices_before) / INDICES_PER_QUAD) as u32;
    }
}

/// Cells in the mask of one slice: one per block of a `CHUNK_SIZE` x `CHUNK_SIZE` plane.
const MASK_CELLS: usize = CHUNK_SIZE * CHUNK_SIZE;

// `solid_slices` keeps one bit per slice in a `u32`, and reads a row of x as contiguous.
const _: () = assert!(CHUNK_SIZE <= u32::BITS as usize);
const _: () = assert!(AXIS_STRIDES[AXIS_X] == 1);

/// Index in the mask of the cell at `u` and `v` on the tangent axes of a face.
const fn mask_index(u: usize, v: usize) -> usize {
    v * CHUNK_SIZE + u
}

/// For each axis, a bit set with bit `i` on when the slice at coordinate `i` along that
/// axis holds at least one solid block. Indexed like [`AXIS_STRIDES`]. All zero means the
/// chunk is empty.
fn solid_slices(chunk: &Chunk) -> [u32; 3] {
    // HOT PATH: one linear pass over the block array, a row of x at a time, so it is
    // cheap enough to run before every mesh and pay for itself on empty chunks.
    let blocks = chunk.blocks();
    let mut solid = [0u32; 3];
    for y in 0..CHUNK_SIZE {
        for z in 0..CHUNK_SIZE {
            let start = y * AXIS_STRIDES[AXIS_Y] + z * AXIS_STRIDES[AXIS_Z];
            let row = &blocks[start..start + CHUNK_SIZE];
            let x_bits = row.iter().enumerate().fold(0u32, |bits, (x, block)| {
                bits | (u32::from(!block.is_air()) << x)
            });
            if x_bits != 0 {
                solid[AXIS_X] |= x_bits;
                solid[AXIS_Y] |= 1 << y;
                solid[AXIS_Z] |= 1 << z;
            }
        }
    }
    solid
}

/// Writes the block ids of the visible faces of one slice into `mask`, air where there is
/// no visible face, and returns whether any face is visible. A slice is the plane of
/// blocks at `slice` along the normal of `face`; the mask cell of the block with
/// coordinates `u` and `v` on the tangent axes is [`mask_index`]`(u, v)`.
fn fill_mask(
    chunk: &Chunk,
    neighbours: &Neighbours<'_>,
    rules: &Rules<'_>,
    face: Face,
    slice: usize,
    mask: &mut [BlockId; MASK_CELLS],
) -> Seen {
    let [normal, u_axis, v_axis] = face.axes();
    let [u_stride, v_stride, normal_stride] =
        [u_axis, v_axis, normal].map(|axis| AXIS_STRIDES[axis]);
    let blocks = chunk.blocks();
    let base = slice * normal_stride;
    // Where the block a face looks at lies, relative to the block, in the flat array. Only
    // meaningful when that block is inside the chunk, that is, not on the border slice.
    // The cast cannot wrap: a stride is at most `CHUNK_SIZE * CHUNK_SIZE`.
    let towards = isize::from(face.offset()[normal]) * normal_stride as isize;
    let on_border = match face.offset()[normal] {
        step if step > 0 => slice == CHUNK_SIZE - 1,
        _ => slice == 0,
    };
    let mut seen = Seen::default();
    for v in 0..CHUNK_SIZE {
        for u in 0..CHUNK_SIZE {
            let index = base + v * v_stride + u * u_stride;
            let block = blocks[index];
            let visible = if block.is_air() {
                false
            } else if on_border {
                let [x, y, z] = cell_coords(face, slice, u, v);
                LocalPos::new(x, y, z)
                    .is_some_and(|pos| is_face_visible(chunk, neighbours, rules, pos, face))
            } else {
                rules.shows(block, blocks[index.wrapping_add_signed(towards)])
            };
            if visible {
                // Only visible faces ask, so the flag lookup is off the common path.
                if rules.is_translucent(block) {
                    seen.water = true;
                } else {
                    seen.opaque = true;
                }
            }
            mask[mask_index(u, v)] = if visible { block } else { BlockId::AIR };
        }
    }
    seen
}

/// What [`fill_mask`] found in a slice.
#[derive(Default)]
struct Seen {
    /// At least one visible face of an opaque block.
    opaque: bool,
    /// At least one visible face of a translucent block.
    water: bool,
}

/// Block coordinates `[x, y, z]` of the cell at `u` and `v` in `slice` of `face`.
fn cell_coords(face: Face, slice: usize, u: usize, v: usize) -> [usize; 3] {
    let [normal, u_axis, v_axis] = face.axes();
    let mut coords = [0; 3];
    coords[normal] = slice;
    coords[u_axis] = u;
    coords[v_axis] = v;
    coords
}

/// A water mask cell without a face. Air has id 0, so a cell with a face is never 0.
const NO_WATER: u32 = 0;
/// A water mask cell holds the block id in its low bits and the water depth above them, so two
/// cells are equal only when block and depth are.
const WATER_KEY_DEPTH_SHIFT: u32 = u16::BITS;

/// Moves the water faces of `mask` into `water_mask`, each tagged with its depth.
fn split_water(
    chunk: &Chunk,
    neighbours: &Neighbours<'_>,
    rules: &Rules<'_>,
    face: Face,
    slice: usize,
    mask: &mut [BlockId; MASK_CELLS],
    water_mask: &mut [u32; MASK_CELLS],
) {
    for v in 0..CHUNK_SIZE {
        for u in 0..CHUNK_SIZE {
            let block = mask[mask_index(u, v)];
            if block.is_air() || !rules.is_translucent(block) {
                continue;
            }
            if rules.tile && face != Face::PosY {
                mask[mask_index(u, v)] = BlockId::AIR;
                continue;
            }
            let depth = water_depth(chunk, neighbours, rules, cell_coords(face, slice, u, v));
            water_mask[mask_index(u, v)] =
                u32::from(block.0) | u32::from(depth) << WATER_KEY_DEPTH_SHIFT;
            mask[mask_index(u, v)] = BlockId::AIR;
        }
    }
}

/// Water cells under the cell at `coords`, itself included, counted down through the chunk and
/// the chunk below, at most [`MAX_WATER_DEPTH`]. A column that is still water at the lowest
/// loaded block (no chunk below) is "deep", [`MAX_WATER_DEPTH`].
fn water_depth(
    chunk: &Chunk,
    neighbours: &Neighbours<'_>,
    rules: &Rules<'_>,
    coords: [usize; 3],
) -> u8 {
    let [x, y, z] = coords;
    let column_start = x * AXIS_STRIDES[AXIS_X] + z * AXIS_STRIDES[AXIS_Z];
    // Counts the water cells from height `top` downwards; true when the run reaches height 0.
    let run_down = |blocks: &[BlockId], top: usize| {
        let mut count = 0;
        for height in (0..=top).rev() {
            if !rules.is_translucent(blocks[column_start + height * AXIS_STRIDES[AXIS_Y]]) {
                return (count, false);
            }
            count += 1;
        }
        (count, true)
    };
    let (mut depth, reaches_bottom) = run_down(chunk.blocks(), y);
    if reaches_bottom {
        if rules.tile {
            return MAX_WATER_DEPTH;
        }
        match neighbours.get(Face::NegY) {
            Some(below) => depth += run_down(below.blocks(), CHUNK_SIZE - 1).0,
            None => return MAX_WATER_DEPTH,
        }
    }
    // Fits u8: clamped to `MAX_WATER_DEPTH`, which is below 256.
    depth.min(usize::from(MAX_WATER_DEPTH)) as u8
}

/// Cuts the water faces left in `water_mask` into rectangles of equal block and depth and
/// appends one packed quad each. The mask is empty afterwards.
fn emit_water(
    mesh: &mut ChunkMesh,
    water_mask: &mut [u32; MASK_CELLS],
    textures: &FaceTextures,
    face: Face,
    slice: usize,
) {
    cut_rectangles(water_mask, NO_WATER, |u, v, width, height, key| {
        let block = BlockId((key & u32::from(u16::MAX)) as u16);
        // Fits u8: the depth was clamped to `MAX_WATER_DEPTH` when the key was made.
        let depth = (key >> WATER_KEY_DEPTH_SHIFT) as u8;
        let (origin, _) = rectangle(face, slice, u, v, width, height);
        // Every coordinate is below `CHUNK_SIZE` (32), so it fits a `u8`.
        let cell = origin.map(|coord| coord as u8);
        mesh.water.push(
            ChunkQuad::new(
                cell,
                width as u8,
                height as u8,
                face,
                textures.get(block, face),
            )
            .with_water_depth(depth),
        );
    });
}

/// Cuts the faces left in `mask` into rectangles and appends one quad per rectangle, with
/// the layer `textures` gives for the block and face.
/// Each rectangle starts at the first free cell in row order, grows along `u` as far as
/// the block stays the same, then along `v` as long as the whole row segment matches.
/// The cells it covers are cleared, so the mask is all air afterwards.
fn emit_rectangles(
    mesh: &mut ChunkMesh,
    mask: &mut [BlockId; MASK_CELLS],
    textures: &FaceTextures,
    face: Face,
    slice: usize,
) {
    cut_rectangles(mask, BlockId::AIR, |u, v, width, height, block| {
        let (origin, extent) = rectangle(face, slice, u, v, width, height);
        // Merging is by block id; the layer is a function of block and face, so one lookup
        // per quad is enough and every cell of the rectangle has the same layer.
        push_quad(mesh, origin, extent, face, textures.get(block, face));
    });
}

/// Calls `emit(u, v, width, height, cell)` for each rectangle of equal cells in `mask`, and
/// sets the cells it covers to `empty`. A cell equal to `empty` is skipped.
fn cut_rectangles<T: Copy + PartialEq>(
    mask: &mut [T; MASK_CELLS],
    empty: T,
    mut emit: impl FnMut(usize, usize, usize, usize, T),
) {
    for v in 0..CHUNK_SIZE {
        let mut u = 0;
        while u < CHUNK_SIZE {
            let cell = mask[mask_index(u, v)];
            if cell == empty {
                u += 1;
                continue;
            }
            let mut width = 1;
            while u + width < CHUNK_SIZE && mask[mask_index(u + width, v)] == cell {
                width += 1;
            }
            let mut height = 1;
            while v + height < CHUNK_SIZE
                && mask[mask_index(u, v + height)..][..width]
                    .iter()
                    .all(|&other| other == cell)
            {
                height += 1;
            }
            for row in v..v + height {
                mask[mask_index(u, row)..][..width].fill(empty);
            }
            emit(u, v, width, height, cell);
            u += width;
        }
    }
}

/// Lowest block and size in blocks along each axis of the rectangle at `u`, `v` of `slice`.
fn rectangle(
    face: Face,
    slice: usize,
    u: usize,
    v: usize,
    width: usize,
    height: usize,
) -> ([usize; 3], [usize; 3]) {
    let [_, u_axis, v_axis] = face.axes();
    let mut extent = [1; 3];
    extent[u_axis] = width;
    extent[v_axis] = height;
    (cell_coords(face, slice, u, v), extent)
}

/// Whether the face of the block at `pos` is shown, see [`Rules::shows`]. Inside the chunk the
/// block it looks at is read directly; across the border it is read from the neighbouring
/// chunk, and a missing chunk counts as air (see [`Rules::shows_towards_missing`]).
fn is_face_visible(
    chunk: &Chunk,
    neighbours: &Neighbours<'_>,
    rules: &Rules<'_>,
    pos: LocalPos,
    face: Face,
) -> bool {
    let block = chunk.get(pos);
    match pos.offset(face.offset()) {
        Some(neighbour) => rules.shows(block, chunk.get(neighbour)),
        None => match neighbours.get(face) {
            Some(other) => rules.shows(block, other.get(pos.wrapped(face.offset()))),
            None => rules.shows_towards_missing(block, face),
        },
    }
}

/// Most vertices a chunk mesh can have: one quad per block face, none merged.
const MAX_VERTICES: usize = Face::COUNT * CHUNK_VOLUME * VERTICES_PER_QUAD;

// Vertex indices are `u32`, so the largest mesh must fit it.
const _: () = assert!(MAX_VERTICES <= u32::MAX as usize);

/// Appends the four vertices and six indices of one rectangle of faces.
///
/// `origin` is the lowest block of the rectangle and `extent` its size in blocks along
/// each axis (1 along the normal of `face`). Both are at most `CHUNK_SIZE` in total
/// reach, so every coordinate fits a `u8`.
fn push_quad(
    mesh: &mut ChunkMesh,
    origin: [usize; 3],
    extent: [usize; 3],
    face: Face,
    texture: TextureLayer,
) {
    // The cast cannot truncate: see `MAX_VERTICES`.
    let base = mesh.vertices.len() as u32;
    for corner in face.corners() {
        // Fits u8: `origin + extent` is at most `CHUNK_SIZE` (32).
        let position =
            std::array::from_fn(|axis| origin[axis] as u8 + corner[axis] * extent[axis] as u8);
        mesh.vertices.push(ChunkVertex {
            position,
            face: face.index(),
            texture,
        });
    }
    mesh.indices
        .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
}

/// Blocks the test tables cover; more than any test chunk uses.
#[cfg(test)]
pub(crate) const TEST_TABLE_BLOCKS: u16 = 256;

/// A table in which every face of block `i` has layer `i`, for tests only (the game uses the
/// registry's real table): the layers of a mesh then read as block ids.
#[cfg(test)]
pub(crate) fn identity_textures() -> FaceTextures {
    FaceTextures::from_layers(
        (0..TEST_TABLE_BLOCKS)
            .map(|id| [TextureLayer(id); Face::COUNT])
            .collect(),
    )
}

/// Quads per face counted from the vertex `face` fields, four vertices per quad: the oracle
/// for `face_quads`, independent of how the mesher fills it.
#[cfg(test)]
pub(crate) fn count_quads_by_face(mesh: &ChunkMesh) -> [u32; Face::COUNT] {
    let mut counts = [0; Face::COUNT];
    for quad in mesh.vertices.chunks(VERTICES_PER_QUAD) {
        counts[usize::from(quad[0].face)] += 1;
    }
    counts
}

/// The simple mesher the greedy one replaced: one unit quad per visible face, with the
/// same visibility rule. It stays as the reference the greedy mesher is checked against.
#[cfg(test)]
pub(crate) fn naive_mesh(
    chunk: &Chunk,
    neighbours: &Neighbours<'_>,
    textures: &FaceTextures,
) -> ChunkMesh {
    let mut mesh = ChunkMesh::default();
    let rules = Rules {
        textures,
        tile: false,
    };
    for pos in LocalPos::all() {
        let block = chunk.get(pos);
        // Water has its own stream; this reference covers the opaque one.
        if block.is_air() || rules.is_translucent(block) {
            continue;
        }
        for face in Face::ALL {
            if is_face_visible(chunk, neighbours, &rules, pos, face) {
                let origin = [pos.x(), pos.y(), pos.z()].map(usize::from);
                push_quad(&mut mesh, origin, [1; 3], face, textures.get(block, face));
            }
        }
    }
    mesh.face_quads = count_quads_by_face(&mesh);
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terrain::TEST_BLOCKS;
    use crate::world::World;
    use crate::{ChunkPos, generate_chunk};

    // The tests mesh with the identity table, so a layer reads as the block id. These
    // wrappers shadow the public functions of the same names.
    fn build_mesh(chunk: &Chunk) -> ChunkMesh {
        super::build_mesh(chunk, &identity_textures())
    }

    fn build_mesh_into(chunk: &Chunk, mesh: &mut ChunkMesh) {
        super::build_mesh_into(chunk, &identity_textures(), mesh);
    }

    fn build_mesh_with_neighbours_into(
        chunk: &Chunk,
        neighbours: &Neighbours<'_>,
        mesh: &mut ChunkMesh,
    ) {
        super::build_mesh_with_neighbours_into(chunk, neighbours, &identity_textures(), mesh);
    }

    fn naive_mesh(chunk: &Chunk, neighbours: &Neighbours<'_>) -> ChunkMesh {
        super::naive_mesh(chunk, neighbours, &identity_textures())
    }

    const STONE: BlockId = BlockId(1);

    /// The terrain of `seed` at the origin, with the ids 1, 2 and 3 for its blocks.
    fn terrain_chunk(seed: u32) -> Chunk {
        crate::generate_terrain(seed, &TEST_BLOCKS)
    }

    fn pos(x: usize, y: usize, z: usize) -> LocalPos {
        LocalPos::new(x, y, z).expect("test coordinates are known to be inside the chunk")
    }

    fn assert_counts(mesh: &ChunkMesh, faces: usize) {
        assert_eq!(mesh.vertices.len(), faces * VERTICES_PER_QUAD);
        assert_eq!(mesh.indices.len(), faces * INDICES_PER_QUAD);
        assert_eq!(mesh.quad_count(), faces);
        let count = mesh.vertices.len();
        assert!(mesh.indices.iter().all(|&i| (i as usize) < count));
    }

    fn single_block_chunk(x: usize, y: usize, z: usize) -> Chunk {
        let mut chunk = Chunk::new();
        chunk.set(pos(x, y, z), STONE);
        chunk
    }

    #[test]
    fn empty_chunk_gives_empty_mesh() {
        let mesh = build_mesh(&Chunk::new());
        assert!(mesh.vertices.is_empty());
        assert!(mesh.indices.is_empty());
    }

    #[test]
    fn empty_chunk_takes_the_fast_path_and_clears_a_reused_mesh() {
        assert_eq!(solid_slices(&Chunk::new()), [0; 3]);
        let mut mesh = build_mesh(&single_block_chunk(1, 2, 3));
        assert_ne!(mesh, ChunkMesh::default());
        build_mesh_into(&Chunk::new(), &mut mesh);
        assert_eq!(mesh, ChunkMesh::default());
    }

    #[test]
    fn solid_slices_mark_exactly_the_slices_with_blocks() {
        let solid = solid_slices(&single_block_chunk(1, 2, 3));
        assert_eq!(solid[AXIS_X], 1 << 1);
        assert_eq!(solid[AXIS_Y], 1 << 2);
        assert_eq!(solid[AXIS_Z], 1 << 3);
    }

    #[test]
    fn single_block_has_six_faces() {
        let mesh = build_mesh(&single_block_chunk(10, 10, 10));
        assert_eq!(mesh.vertices.len(), 24);
        assert_eq!(mesh.indices.len(), 36);
        assert_counts(&mesh, 6);
    }

    #[test]
    fn adjacent_blocks_hide_touching_faces() {
        let mut chunk = single_block_chunk(10, 10, 10);
        chunk.set(pos(11, 10, 10), STONE);
        // Ten visible faces, and the four long sides of the pair merge in twos: 6 quads.
        assert_eq!(naive_mesh(&chunk, &Neighbours::none()).quad_count(), 10);
        assert_counts(&build_mesh(&chunk), 6);
    }

    #[test]
    fn solid_chunk_gives_only_outer_shell_in_six_quads() {
        let mesh = build_mesh(&solid_chunk());
        assert_counts(&mesh, Face::COUNT);
        // Each quad covers a whole side of the chunk.
        let side = CHUNK_SIZE as u8;
        assert!(
            mesh.vertices
                .iter()
                .all(|v| v.position.iter().all(|&c| c == 0 || c == side))
        );
    }

    #[test]
    fn corner_block_keeps_all_faces() {
        assert_counts(&build_mesh(&single_block_chunk(0, 0, 0)), 6);
        let last = CHUNK_SIZE - 1;
        assert_counts(&build_mesh(&single_block_chunk(last, last, last)), 6);
    }

    #[test]
    fn far_edge_vertices_reach_chunk_size() {
        let last = CHUNK_SIZE - 1;
        let mesh = build_mesh(&single_block_chunk(last, last, last));
        let max = mesh.vertices.iter().flat_map(|v| v.position).max();
        assert_eq!(max, Some(CHUNK_SIZE as u8));
    }

    fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
        [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
    }

    fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    }

    fn position(mesh: &ChunkMesh, index: u32) -> [f32; 3] {
        mesh.vertices[index as usize].position.map(f32::from)
    }

    #[test]
    fn triangles_face_away_from_the_block() {
        let mesh = build_mesh(&single_block_chunk(10, 10, 10));
        for triangle in mesh.indices.chunks(3) {
            let [a, b, c] = [0, 1, 2].map(|i| position(&mesh, triangle[i]));
            let normal = cross(sub(b, a), sub(c, a));
            let face = Face::ALL[mesh.vertices[triangle[0] as usize].face as usize];
            // Unit quads: the cross product is exactly the face offset, which points
            // out of the block. A face wound the wrong way would give the opposite vector.
            assert_eq!(normal, face.offset().map(f32::from));
        }
    }

    #[test]
    fn build_into_reused_mesh_equals_fresh_mesh() {
        let mut solid = Chunk::new();
        let mut checkerboard = Chunk::new();
        for p in LocalPos::all() {
            solid.set(p, STONE);
            if (p.x() + p.y() + p.z()) % 2 == 0 {
                checkerboard.set(p, STONE);
            }
        }
        let chunks = [
            Chunk::new(),
            single_block_chunk(10, 10, 10),
            solid,
            checkerboard,
            terrain_chunk(1),
            terrain_chunk(2),
        ];
        // Start from a mesh far bigger than any result but the checkerboard, so stale
        // contents would show if they leaked through.
        let mut mesh = build_mesh(&chunks[3]);
        for chunk in &chunks {
            build_mesh_into(chunk, &mut mesh);
            assert_eq!(mesh, build_mesh(chunk));
        }
    }

    #[test]
    fn build_into_keeps_capacity() {
        let chunk = single_block_chunk(10, 10, 10);
        let mut mesh = build_mesh(&terrain_chunk(1));
        let capacity = mesh.vertices.capacity();
        build_mesh_into(&chunk, &mut mesh);
        assert_eq!(mesh.vertices.len(), 24);
        assert_eq!(mesh.vertices.capacity(), capacity);
    }

    fn solid_chunk() -> Chunk {
        let mut chunk = Chunk::new();
        for p in LocalPos::all() {
            chunk.set(p, STONE);
        }
        chunk
    }

    fn mesh_with(chunk: &Chunk, neighbours: &Neighbours<'_>) -> ChunkMesh {
        let mut mesh = ChunkMesh::default();
        build_mesh_with_neighbours_into(chunk, neighbours, &mut mesh);
        mesh
    }

    /// Neighbours with the same chunk on the sides in `present` and nothing elsewhere.
    fn neighbours_on<'a>(chunk: &'a Chunk, present: &[Face]) -> Neighbours<'a> {
        Neighbours::new(Face::ALL.map(|face| present.contains(&face).then_some(chunk)))
    }

    fn checkerboard_chunk() -> Chunk {
        let mut chunk = Chunk::new();
        for p in LocalPos::all() {
            if (p.x() + p.y() + p.z()) % 2 == 0 {
                chunk.set(p, STONE);
            }
        }
        chunk
    }

    /// The old per-block mesher written once more, independently of `is_face_visible`: a
    /// face is hidden by a solid block inside the chunk and never by anything outside it.
    /// It guards the visibility rule itself, which `naive_mesh` shares with the mesher.
    fn count_visible_faces_without_neighbours(chunk: &Chunk) -> usize {
        let mut count = 0;
        for pos in LocalPos::all() {
            for face in Face::ALL {
                let hidden = pos
                    .offset(face.offset())
                    .is_some_and(|next| !chunk.get(next).is_air());
                if !chunk.get(pos).is_air() && !hidden {
                    count += 1;
                }
            }
        }
        count
    }

    #[test]
    fn naive_reference_matches_an_independent_face_count() {
        for chunk in [
            single_block_chunk(10, 10, 10),
            solid_chunk(),
            checkerboard_chunk(),
            terrain_chunk(1),
            terrain_chunk(2),
        ] {
            let naive = naive_mesh(&chunk, &Neighbours::none());
            assert_eq!(
                naive.quad_count(),
                count_visible_faces_without_neighbours(&chunk)
            );
        }
    }

    /// Every visible face as `(face index, layer, block position)`, one entry per
    /// unit square of every quad, sorted. A merged quad is expanded into its squares, so
    /// two meshes with the same list cover the same squares with the same layers (the
    /// block ids, under the identity table) no matter how the squares are grouped into
    /// quads. The block position (not the position of the square) identifies a face: the
    /// square of a positive face lies one block further along its normal.
    fn unit_faces(mesh: &ChunkMesh) -> Vec<(u8, u16, [i32; 3])> {
        let mut faces = Vec::new();
        for quad in mesh.vertices.chunks(VERTICES_PER_QUAD) {
            let face = Face::ALL[usize::from(quad[0].face)];
            let low: [i32; 3] = std::array::from_fn(|axis| {
                quad.iter()
                    .map(|v| i32::from(v.position[axis]))
                    .min()
                    .unwrap_or(0)
            });
            let high: [i32; 3] = std::array::from_fn(|axis| {
                quad.iter()
                    .map(|v| i32::from(v.position[axis]))
                    .max()
                    .unwrap_or(0)
            });
            let offset = face.offset();
            let [normal, u, v] = face.axes();
            assert_eq!(high[normal] - low[normal], 0, "a quad is flat");
            for a in low[u]..high[u] {
                for b in low[v]..high[v] {
                    let mut block = low;
                    block[normal] -= i32::from(offset[normal].max(0));
                    block[u] = a;
                    block[v] = b;
                    faces.push((quad[0].face, quad[0].texture.0, block));
                }
            }
        }
        faces.sort_unstable();
        faces
    }

    /// Asserts the geometry of `mesh` is sound and covers exactly the squares of the naive
    /// mesh, each once, with no more quads than the naive mesh. Returns the quad counts
    /// as `(greedy, naive)`.
    ///
    /// It runs twice: with the identity table, and with [`face_layer_textures`], where the
    /// faces of one block differ, so a layer taken from the wrong face shows up.
    fn assert_matches_naive(chunk: &Chunk, neighbours: &Neighbours<'_>) -> (usize, usize) {
        let counts = assert_matches_naive_with(chunk, neighbours, &identity_textures());
        let by_face = assert_matches_naive_with(chunk, neighbours, &face_layer_textures());
        assert_eq!(counts, by_face, "the layers must not change the merging");
        counts
    }

    fn assert_matches_naive_with(
        chunk: &Chunk,
        neighbours: &Neighbours<'_>,
        textures: &FaceTextures,
    ) -> (usize, usize) {
        let mut greedy = ChunkMesh::default();
        super::build_mesh_with_neighbours_into(chunk, neighbours, textures, &mut greedy);
        let naive = super::naive_mesh(chunk, neighbours, textures);
        assert_valid(&greedy);
        let faces = unit_faces(&greedy);
        assert_eq!(faces, unit_faces(&naive));
        let mut unique = faces.clone();
        unique.dedup();
        assert_eq!(unique.len(), faces.len(), "quads must not overlap");
        assert!(greedy.quad_count() <= naive.quad_count());
        (greedy.quad_count(), naive.quad_count())
    }

    /// Indices in range, six per four vertices, positions within the chunk, and every quad
    /// wound so that its normal points along its face, with the length of its area.
    fn assert_valid(mesh: &ChunkMesh) {
        assert_counts(mesh, mesh.vertices.len() / VERTICES_PER_QUAD);
        let size = CHUNK_SIZE as u8;
        assert!(
            mesh.vertices
                .iter()
                .all(|v| v.position.iter().all(|&c| c <= size))
        );
        for (quad, triangles) in mesh
            .vertices
            .chunks(VERTICES_PER_QUAD)
            .zip(mesh.indices.chunks(INDICES_PER_QUAD))
        {
            let face = Face::ALL[usize::from(quad[0].face)];
            let [a, b, c, d] = [0, 1, 2, 3].map(|i| quad[i].position.map(f32::from));
            // The four corners form a parallelogram, so the first two edges give the area.
            assert_eq!(sub(d, a), sub(c, b));
            let normal = cross(sub(b, a), sub(d, a));
            let area = (0..3).map(|i| normal[i].abs()).sum::<f32>();
            assert!(area >= 1.0);
            let expected = face.offset().map(|step| f32::from(step) * area);
            assert_eq!(normal, expected, "{face:?} winding");
            // The triangle pattern is the same as for a unit quad.
            let base = triangles[0];
            assert_eq!(
                triangles,
                [base, base + 1, base + 2, base, base + 2, base + 3]
            );
        }
    }

    /// A small deterministic generator (xorshift32), so the random tests need no crate and
    /// give the same chunks on every run.
    struct Rng(u32);

    impl Rng {
        fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0
        }
    }

    /// A chunk of `kinds` block kinds in cubic clumps of `clump` blocks, solid with the
    /// given chance in percent. Clumps of one block give noise; larger ones give runs that merge.
    fn random_chunk(rng: &mut Rng, kinds: u32, clump: usize, solid_percent: u32) -> Chunk {
        let cells = CHUNK_SIZE.div_ceil(clump);
        let mut table = vec![BlockId::AIR; cells * cells * cells];
        for cell in &mut table {
            if rng.next() % 100 < solid_percent {
                *cell = BlockId((rng.next() % kinds + 1) as u16);
            }
        }
        let mut chunk = Chunk::new();
        for p in LocalPos::all() {
            let [x, y, z] = [p.x(), p.y(), p.z()].map(|c| usize::from(c) / clump);
            chunk.set(p, table[(y * cells + z) * cells + x]);
        }
        chunk
    }

    /// Seeds, kinds, clump sizes and densities of the random chunks.
    fn random_chunks() -> Vec<Chunk> {
        let mut rng = Rng(0x9E37_79B9);
        let mut chunks = Vec::new();
        for (kinds, clump, percent) in [(1, 1, 50), (3, 1, 70), (2, 3, 60), (3, 5, 50), (4, 8, 80)]
        {
            for _ in 0..4 {
                chunks.push(random_chunk(&mut rng, kinds, clump, percent));
            }
        }
        chunks
    }

    #[test]
    fn greedy_covers_the_same_squares_as_the_naive_mesher_on_random_chunks() {
        let mut merged_somewhere = false;
        for chunk in &random_chunks() {
            let (greedy, naive) = assert_matches_naive(chunk, &Neighbours::none());
            merged_somewhere |= greedy < naive;
        }
        assert!(
            merged_somewhere,
            "the clumped chunks must give something to merge"
        );
    }

    #[test]
    fn greedy_covers_the_same_squares_with_random_neighbours() {
        let mut rng = Rng(0x1234_5678);
        let chunks = random_chunks();
        let around: Vec<Chunk> = (0..Face::COUNT)
            .map(|_| random_chunk(&mut rng, 2, 4, 60))
            .collect();
        for (i, chunk) in chunks.iter().enumerate() {
            // Leave a different side out each time so missing neighbours are covered too.
            let missing = i % (Face::COUNT + 1);
            let sides = std::array::from_fn(|side| (side != missing).then(|| &around[side]));
            assert_matches_naive(chunk, &Neighbours::new(sides));
        }
    }

    #[test]
    fn greedy_covers_the_same_squares_on_terrain() {
        for seed in 1..=3 {
            let (greedy, naive) = assert_matches_naive(&terrain_chunk(seed), &Neighbours::none());
            assert!(greedy < naive);
        }
    }

    #[test]
    fn greedy_covers_the_same_squares_on_terrain_with_neighbours() {
        let world = terrain_world();
        for (chunk_pos, chunk) in world.iter() {
            assert_matches_naive(chunk, &world.neighbours(chunk_pos));
        }
    }

    #[test]
    fn flat_slab_merges_to_six_quads() {
        let mut slab = Chunk::new();
        for p in LocalPos::all().filter(|p| p.y() < 8) {
            slab.set(p, STONE);
        }
        let (greedy, naive) = assert_matches_naive(&slab, &Neighbours::none());
        assert_eq!(greedy, Face::COUNT);
        assert!(naive > greedy);
    }

    #[test]
    fn checkerboard_cannot_merge() {
        let (greedy, naive) = assert_matches_naive(&checkerboard_chunk(), &Neighbours::none());
        assert_eq!(greedy, naive);
    }

    #[test]
    fn different_blocks_do_not_merge() {
        let dirt = BlockId(2);
        let mut chunk = Chunk::new();
        for x in 0..4 {
            chunk.set(pos(x, 0, 0), if x < 2 { STONE } else { dirt });
        }
        let mesh = build_mesh(&chunk);
        // Top, bottom, front and back each split in two by the block change; the two
        // ends are one square each, and the shared faces are hidden.
        assert_eq!(mesh.quad_count(), 4 * 2 + 2);
        assert_valid(&mesh);
    }

    #[test]
    fn an_l_shape_is_cut_into_two_rectangles() {
        let mut chunk = Chunk::new();
        for (x, z) in [(0, 0), (1, 0), (2, 0), (0, 1), (0, 2)] {
            chunk.set(pos(x, 0, z), STONE);
        }
        let mesh = build_mesh(&chunk);
        let top = mesh
            .vertices
            .chunks(VERTICES_PER_QUAD)
            .filter(|q| q[0].face == Face::PosY.index());
        assert_eq!(top.count(), 2);
    }

    #[test]
    fn neighbours_split_a_quad_where_they_hide_part_of_a_face() {
        // A slab with a solid block in the neighbour across the middle of its +X side.
        let mut slab = Chunk::new();
        for p in LocalPos::all().filter(|p| p.y() < 4) {
            slab.set(p, STONE);
        }
        let mut wall = Chunk::new();
        wall.set(pos(0, 1, 7), STONE);
        let mesh = mesh_with(&slab, &neighbours_on(&wall, &[Face::PosX]));
        let x_faces = mesh
            .vertices
            .chunks(VERTICES_PER_QUAD)
            .filter(|q| q[0].face == Face::PosX.index());
        // The hole is in the second row of a 32x4 face (rows run along y). Verified by running
        // the algorithm: the full row below the hole is one quad; the row of the hole leaves a
        // left and a right block, each growing up over the two rows above; and the cell
        // above the hole is a fourth quad, two rows tall.
        assert_eq!(x_faces.count(), 4);
        assert_matches_naive(&slab, &neighbours_on(&wall, &[Face::PosX]));
    }

    #[test]
    fn quad_count_counts_faces() {
        assert_eq!(ChunkMesh::default().quad_count(), 0);
        let mesh = build_mesh(&single_block_chunk(3, 3, 3));
        assert_eq!(mesh.quad_count(), Face::COUNT);
    }

    /// A block of a chunk on the border `face` looks at, away from the corners.
    fn border_block(face: Face) -> [usize; 3] {
        let mut block = [5, 7, 9];
        for (axis, step) in face.offset().into_iter().enumerate() {
            match step {
                1 => block[axis] = CHUNK_SIZE - 1,
                -1 => block[axis] = 0,
                _ => {}
            }
        }
        block
    }

    /// The block across the border from `block`, in the chunk on the side of `face`.
    fn block_across(block: [usize; 3], face: Face) -> [usize; 3] {
        let mut across = block;
        for (axis, step) in face.offset().into_iter().enumerate() {
            match step {
                1 => across[axis] = 0,
                -1 => across[axis] = CHUNK_SIZE - 1,
                _ => {}
            }
        }
        across
    }

    fn chunk_with(block: [usize; 3]) -> Chunk {
        let mut chunk = Chunk::new();
        chunk.set(pos(block[0], block[1], block[2]), STONE);
        chunk
    }

    #[test]
    fn a_marker_block_across_each_border_hides_exactly_the_face_that_touches_it() {
        for face in Face::ALL {
            let block = border_block(face);
            let chunk = chunk_with(block);
            let marker = chunk_with(block_across(block, face));
            let mesh = mesh_with(&chunk, &neighbours_on(&marker, &[face]));
            assert_counts(&mesh, Face::COUNT - 1);
            assert!(
                mesh.vertices.iter().all(|v| v.face != face.index()),
                "{face:?}"
            );
        }
    }

    #[test]
    fn a_marker_block_beside_the_touching_one_hides_nothing() {
        for face in Face::ALL {
            let block = border_block(face);
            let chunk = chunk_with(block);
            // Shift the marker by one block along each of the two axes parallel to the border.
            for axis in (0..3).filter(|&axis| face.offset()[axis] == 0) {
                let mut beside = block_across(block, face);
                beside[axis] += 1;
                let marker = chunk_with(beside);
                let mesh = mesh_with(&chunk, &neighbours_on(&marker, &[face]));
                assert_counts(&mesh, Face::COUNT);
            }
        }
    }

    #[test]
    fn touching_solid_chunks_hide_their_shared_faces() {
        let (left, right) = (solid_chunk(), solid_chunk());
        // The five other sides remain, one merged quad each.
        let expected = Face::COUNT - 1;
        // `right` lies on the +X side of `left`, and `left` on the -X side of `right`.
        let left_mesh = mesh_with(&left, &neighbours_on(&right, &[Face::PosX]));
        let right_mesh = mesh_with(&right, &neighbours_on(&left, &[Face::NegX]));
        assert_eq!(left_mesh.quad_count(), expected);
        assert_eq!(right_mesh.quad_count(), expected);
        assert!(
            left_mesh
                .vertices
                .iter()
                .all(|v| v.face != Face::PosX.index())
        );
        assert!(
            right_mesh
                .vertices
                .iter()
                .all(|v| v.face != Face::NegX.index())
        );
    }

    #[test]
    fn solid_chunk_inside_solid_chunks_has_no_mesh() {
        let solid = solid_chunk();
        let mesh = mesh_with(&solid, &neighbours_on(&solid, &Face::ALL));
        assert!(mesh.vertices.is_empty());
        assert!(mesh.indices.is_empty());
    }

    #[test]
    fn one_missing_neighbour_leaves_exactly_that_face() {
        let solid = solid_chunk();
        for missing in Face::ALL {
            let present: Vec<Face> = Face::ALL.into_iter().filter(|&f| f != missing).collect();
            let mesh = mesh_with(&solid, &neighbours_on(&solid, &present));
            assert_eq!(mesh.quad_count(), 1, "missing {missing:?}");
            assert!(mesh.vertices.iter().all(|v| v.face == missing.index()));
        }
    }

    #[test]
    fn air_neighbours_keep_the_border_faces() {
        let air = Chunk::new();
        let solid = solid_chunk();
        let mesh = mesh_with(&solid, &neighbours_on(&air, &Face::ALL));
        assert_eq!(mesh, build_mesh(&solid));
        assert_counts(&mesh, Face::COUNT);
    }

    #[test]
    fn corner_block_is_hidden_only_by_the_block_that_touches_it() {
        let last = CHUNK_SIZE - 1;
        let chunk = single_block_chunk(0, 0, 0);
        // One solid block in the neighbour, directly across the border from the corner.
        let across = [
            (Face::NegX, pos(last, 0, 0), pos(last, 1, 0)),
            (Face::NegY, pos(0, last, 0), pos(1, last, 0)),
            (Face::NegZ, pos(0, 0, last), pos(1, 0, last)),
        ];
        for (face, touching, beside) in across {
            let mut other = Chunk::new();
            other.set(touching, STONE);
            let mut sides = [None; Face::COUNT];
            sides[usize::from(face.index())] = Some(&other);
            let mesh = mesh_with(&chunk, &Neighbours::new(sides));
            assert_counts(&mesh, 5);
            assert!(mesh.vertices.iter().all(|v| v.face != face.index()));

            // A solid block next to the touching one does not hide anything.
            let mut near = Chunk::new();
            near.set(beside, STONE);
            sides[usize::from(face.index())] = Some(&near);
            assert_counts(&mesh_with(&chunk, &Neighbours::new(sides)), 6);
        }
    }

    /// 3x3x3 chunks of terrain (seed 1) around the origin chunk. The layer `y = 1` is all
    /// air and the layer `y = -1` all stone, so the vertical neighbours see real data.
    fn terrain_world() -> World {
        let mut world = World::new();
        for y in -1..=1 {
            for z in -1..=1 {
                for x in -1..=1 {
                    let pos = ChunkPos::new(x, y, z);
                    world.insert(pos, generate_chunk(1, pos, &TEST_BLOCKS));
                }
            }
        }
        world
    }

    /// Number of face pairs hidden between two chunks, counted block by block: both
    /// facing blocks are solid. `first_edge` and `second_edge` map a position along the
    /// shared border to the facing block of each chunk.
    fn hidden_pairs(
        first: &Chunk,
        second: &Chunk,
        edge: impl Fn(usize, usize) -> ([usize; 3], [usize; 3]),
    ) -> usize {
        let mut count = 0;
        for i in 0..CHUNK_SIZE {
            for j in 0..CHUNK_SIZE {
                let ([ax, ay, az], [bx, by, bz]) = edge(i, j);
                let solid = |chunk: &Chunk, x, y, z| !chunk.get(pos(x, y, z)).is_air();
                if solid(first, ax, ay, az) && solid(second, bx, by, bz) {
                    count += 1;
                }
            }
        }
        count
    }

    #[test]
    fn world_of_terrain_hides_exactly_the_touching_border_faces() {
        let world = terrain_world();
        let last = CHUNK_SIZE - 1;
        let mut isolated = 0;
        let mut meshed = 0;
        let mut hidden = 0;
        let mut mesh = ChunkMesh::default();
        for (chunk_pos, chunk) in world.iter() {
            // Quads are merged, so count the unit squares they cover.
            isolated += unit_faces(&build_mesh(chunk)).len();
            build_mesh_with_neighbours_into(chunk, &world.neighbours(chunk_pos), &mut mesh);
            meshed += unit_faces(&mesh).len();
            assert_no_face_towards_solid(&world, chunk_pos, &mesh);
            // Each pair of chunks is visited once, from its lower chunk.
            if let Some(next) = world.get(chunk_pos.neighbour(Face::PosX)) {
                hidden += hidden_pairs(chunk, next, |y, z| ([last, y, z], [0, y, z]));
            }
            if let Some(next) = world.get(chunk_pos.neighbour(Face::PosZ)) {
                hidden += hidden_pairs(chunk, next, |x, y| ([x, y, last], [x, y, 0]));
            }
            if let Some(next) = world.get(chunk_pos.neighbour(Face::PosY)) {
                hidden += hidden_pairs(chunk, next, |x, z| ([x, last, z], [x, 0, z]));
            }
        }
        assert!(
            hidden > 0,
            "the test needs border faces that are really hidden"
        );
        assert_eq!(meshed, isolated - 2 * hidden);
    }

    /// Brute force: no square of `mesh` may look at a solid block of a neighbouring chunk.
    fn assert_no_face_towards_solid(world: &World, chunk_pos: ChunkPos, mesh: &ChunkMesh) {
        let size = CHUNK_SIZE as i32;
        for (face_index, _, block) in unit_faces(mesh) {
            let face = Face::ALL[usize::from(face_index)];
            let offset = face.offset();
            let target: [i32; 3] =
                std::array::from_fn(|axis| block[axis] + i32::from(offset[axis]));
            if target.iter().all(|&c| (0..size).contains(&c)) {
                continue;
            }
            let Some(other) = world.get(chunk_pos.neighbour(face)) else {
                continue;
            };
            let wrapped = target.map(|c| c.rem_euclid(size) as usize);
            assert!(
                other.get(pos(wrapped[0], wrapped[1], wrapped[2])).is_air(),
                "{chunk_pos:?}: quad of block {block:?} faces a solid block"
            );
        }
    }

    #[test]
    fn face_axes_follow_the_normal_and_the_memory_order() {
        for face in Face::ALL {
            let [normal, u, v] = face.axes();
            assert_ne!(face.offset()[normal], 0);
            assert_eq!(face.offset().iter().filter(|&&step| step != 0).count(), 1);
            let mut all = [normal, u, v];
            all.sort_unstable();
            assert_eq!(all, [AXIS_X, AXIS_Y, AXIS_Z]);
            assert!(AXIS_STRIDES[u] < AXIS_STRIDES[v]);
        }
    }

    #[test]
    fn face_indices_are_stable() {
        for (i, face) in Face::ALL.iter().enumerate() {
            assert_eq!(face.index() as usize, i);
        }
    }

    #[test]
    fn face_all_order_is_the_index_order() {
        // `face_quads` and `face_index_range` rely on `Face::ALL[i].index() == i`.
        for (i, face) in Face::ALL.into_iter().enumerate() {
            assert_eq!(usize::from(face.index()), i);
        }
    }

    /// A table where block 1 has a different layer on its top, its sides and its bottom,
    /// like grass, and block 2 has one layer everywhere.
    fn grass_textures() -> (FaceTextures, [TextureLayer; 3]) {
        let [top, side, bottom] = [TextureLayer(10), TextureLayer(11), TextureLayer(12)];
        let grass = Face::ALL.map(|face| match face {
            Face::PosY => top,
            Face::NegY => bottom,
            _ => side,
        });
        let dirt = [bottom; Face::COUNT];
        let table =
            FaceTextures::from_layers(vec![[TextureLayer::MISSING; Face::COUNT], grass, dirt]);
        (table, [top, side, bottom])
    }

    /// Layers a block has in [`face_layer_textures`]: top, sides, bottom.
    const LAYERS_PER_BLOCK: u16 = 3;

    /// The layer of `face` of `block` in [`face_layer_textures`]: three layers per block, one
    /// for the top, one shared by the four sides and one for the bottom, like grass. Every
    /// block gets its own layers, so a wrong block or a wrong face gives a wrong number.
    fn layer_of(block: BlockId, face: Face) -> TextureLayer {
        let kind = match face {
            Face::PosY => 0,
            Face::NegY => 2,
            _ => 1,
        };
        TextureLayer(block.0 * LAYERS_PER_BLOCK + kind)
    }

    fn face_layer_textures() -> FaceTextures {
        FaceTextures::from_layers(
            (0..TEST_TABLE_BLOCKS)
                .map(|id| Face::ALL.map(|face| layer_of(BlockId(id), face)))
                .collect(),
        )
    }

    #[test]
    fn a_patch_of_grass_merges_into_quads_with_the_layer_of_their_face() {
        let grass = BlockId(1);
        let mut chunk = Chunk::new();
        for x in 4..7 {
            for z in 4..7 {
                chunk.set(pos(x, 4, z), grass);
            }
        }
        let mesh = super::build_mesh(&chunk, &face_layer_textures());
        // One quad per face of the 3 x 3 x 1 slab: the merge must not split by layer.
        assert_counts(&mesh, Face::COUNT);
        assert_valid(&mesh);
        for quad in mesh.vertices.chunks(VERTICES_PER_QUAD) {
            let face = Face::ALL[usize::from(quad[0].face)];
            let expected = layer_of(grass, face);
            assert!(quad.iter().all(|vertex| vertex.texture == expected));
        }
        let layer_of_face = |wanted: Face| {
            mesh.vertices
                .chunks(VERTICES_PER_QUAD)
                .find(|quad| quad[0].face == wanted.index())
                .map(|quad| quad[0].texture)
        };
        // Literal numbers: top 3, sides 4, bottom 5. A swapped top and bottom fails here.
        assert_eq!(layer_of_face(Face::PosY), Some(TextureLayer(3)));
        assert_eq!(layer_of_face(Face::NegY), Some(TextureLayer(5)));
        assert_eq!(layer_of_face(Face::PosX), Some(TextureLayer(4)));
    }

    #[test]
    fn a_grass_block_gets_different_layers_on_top_side_and_bottom() {
        let (table, [top, side, bottom]) = grass_textures();
        let mesh = super::build_mesh(&single_block_chunk(10, 10, 10), &table);
        assert_counts(&mesh, 6);
        for quad in mesh.vertices.chunks(VERTICES_PER_QUAD) {
            let expected = match Face::ALL[usize::from(quad[0].face)] {
                Face::PosY => top,
                Face::NegY => bottom,
                _ => side,
            };
            assert!(quad.iter().all(|vertex| vertex.texture == expected));
        }
    }

    #[test]
    fn merging_stays_by_block_even_when_layers_coincide() {
        // Dirt shares the grass bottom layer, yet the two blocks stay separate quads.
        let (table, _) = grass_textures();
        let mut chunk = Chunk::new();
        chunk.set(pos(4, 4, 4), BlockId(1));
        chunk.set(pos(5, 4, 4), BlockId(2));
        let mesh = super::build_mesh(&chunk, &table);
        // Each block has six faces, and the two touching faces are hidden; no side merges.
        assert_counts(&mesh, 10);
    }

    #[test]
    fn an_unknown_block_gets_the_missing_layer() {
        let mesh = super::build_mesh(&single_block_chunk(1, 1, 1), &FaceTextures::default());
        assert!(
            mesh.vertices
                .iter()
                .all(|v| v.texture == TextureLayer::MISSING)
        );
    }

    /// Meshes the tests check for face groups: plain shapes, noise and terrain, alone and
    /// with all neighbours present.
    fn grouped_meshes() -> Vec<ChunkMesh> {
        let world = terrain_world();
        let mut meshes: Vec<ChunkMesh> = random_chunks().iter().map(build_mesh).collect();
        meshes.push(build_mesh(&solid_chunk()));
        meshes.push(build_mesh(&checkerboard_chunk()));
        meshes.push(build_mesh(&terrain_chunk(1)));
        for (chunk_pos, chunk) in world.iter() {
            meshes.push(mesh_with(chunk, &world.neighbours(chunk_pos)));
        }
        meshes
    }

    #[test]
    fn face_quads_sum_to_the_quad_count() {
        for mesh in grouped_meshes() {
            let sum: u32 = mesh.face_quads.iter().sum();
            assert_eq!(sum as usize, mesh.quad_count());
        }
    }

    #[test]
    fn face_index_ranges_are_contiguous_and_cover_all_indices_in_face_order() {
        for mesh in grouped_meshes() {
            let mut next = 0;
            for face in Face::ALL {
                let range = mesh.face_index_range(face);
                assert_eq!(range.start, next, "{face:?} starts where the last ended");
                assert_eq!(
                    (range.end - range.start) as usize,
                    mesh.face_quads[usize::from(face.index())] as usize * INDICES_PER_QUAD
                );
                next = range.end;
            }
            assert_eq!(next as usize, mesh.indices.len());
        }
    }

    #[test]
    fn every_quad_in_a_face_range_looks_that_way() {
        let mut nonempty_ranges = [false; Face::COUNT];
        for mesh in grouped_meshes() {
            for face in Face::ALL {
                let range = mesh.face_index_range(face);
                let range = range.start as usize..range.end as usize;
                nonempty_ranges[usize::from(face.index())] |= !range.is_empty();
                for &index in &mesh.indices[range] {
                    assert_eq!(mesh.vertices[index as usize].face, face.index());
                }
            }
        }
        assert!(nonempty_ranges.iter().all(|&filled| filled));
    }

    #[test]
    fn vertices_are_grouped_by_face_too() {
        for mesh in grouped_meshes() {
            let faces: Vec<u8> = mesh.vertices.iter().map(|v| v.face).collect();
            assert!(faces.is_sorted(), "vertices follow Face::ALL order");
        }
    }

    #[test]
    fn single_block_has_one_quad_per_face_in_its_own_range() {
        let mesh = build_mesh(&single_block_chunk(10, 10, 10));
        assert_eq!(mesh.face_quads, [1; Face::COUNT]);
        for (i, face) in Face::ALL.into_iter().enumerate() {
            let start = (i * INDICES_PER_QUAD) as u32;
            assert_eq!(mesh.face_index_range(face), start..start + 6);
        }
        assert_eq!(ChunkMesh::default().face_index_range(Face::NegZ), 0..0);
    }

    #[test]
    fn reused_scratch_resets_face_quads() {
        let mut mesh = build_mesh(&terrain_chunk(1));
        assert_ne!(mesh.face_quads, [0; Face::COUNT]);
        build_mesh_into(&single_block_chunk(3, 3, 3), &mut mesh);
        assert_eq!(mesh.face_quads, [1; Face::COUNT]);
        build_mesh_into(&Chunk::new(), &mut mesh);
        assert_eq!(mesh.face_quads, [0; Face::COUNT]);
        assert_eq!(mesh.face_index_range(Face::PosY), 0..0);
    }

    #[test]
    fn face_quads_match_the_faces_of_the_vertices() {
        for mesh in grouped_meshes() {
            assert_eq!(mesh.face_quads, count_quads_by_face(&mesh));
        }
        let naive = naive_mesh(&terrain_chunk(1), &Neighbours::none());
        assert_eq!(naive.face_quads, count_quads_by_face(&naive));
    }

    #[test]
    fn vertex_size_is_pinned() {
        assert_eq!(std::mem::size_of::<ChunkVertex>(), 6);
    }

    // Translucent blocks (decision 0020).

    const WATER: BlockId = TEST_BLOCKS.water;

    /// The identity table with water marked translucent.
    fn water_textures() -> FaceTextures {
        identity_textures().with_translucent(&[WATER])
    }

    /// Meshes with the water table.
    fn water_mesh(chunk: &Chunk, neighbours: &Neighbours<'_>) -> ChunkMesh {
        let mut mesh = ChunkMesh::default();
        super::build_mesh_with_neighbours_into(chunk, neighbours, &water_textures(), &mut mesh);
        mesh
    }

    fn filled(block: BlockId) -> Chunk {
        let mut chunk = Chunk::new();
        for p in LocalPos::all() {
            chunk.set(p, block);
        }
        chunk
    }

    /// Sets every block of the box `x`, `y`, `z` (ranges) to `block`.
    fn fill_box(
        chunk: &mut Chunk,
        x: std::ops::Range<usize>,
        y: std::ops::Range<usize>,
        z: std::ops::Range<usize>,
        block: BlockId,
    ) {
        for (x, y, z) in x
            .flat_map(|x| y.clone().map(move |y| (x, y)))
            .flat_map(|(x, y)| z.clone().map(move |z| (x, y, z)))
        {
            chunk.set(pos(x, y, z), block);
        }
    }

    /// Neighbours with `other` on the side of `face` only.
    fn next_to(face: Face, other: &Chunk) -> Neighbours<'_> {
        Neighbours::new(Face::ALL.map(|f| (f == face).then_some(other)))
    }

    /// The water quads looking along `face`.
    fn water_quads(mesh: &ChunkMesh, face: Face) -> Vec<ChunkQuad> {
        mesh.water
            .iter()
            .copied()
            .filter(|quad| quad.face() == face)
            .collect()
    }

    /// A pool: stone up to y = 7 everywhere, water in x and z 8..16 from y = 4 to 7.
    fn pool() -> Chunk {
        let mut chunk = Chunk::new();
        fill_box(&mut chunk, 0..32, 0..8, 0..32, STONE);
        fill_box(&mut chunk, 8..16, 4..8, 8..16, WATER);
        chunk
    }

    #[test]
    fn the_bed_and_walls_under_a_pool_are_meshed_and_no_water_face_is_hidden_wrongly() {
        let chunk = pool();
        let mesh = water_mesh(&chunk, &Neighbours::none());
        // One water quad: the top. Its sides and bottom touch stone, so they are hidden.
        assert_eq!(mesh.water.len(), 1);
        let top = mesh.water[0];
        assert_eq!(top.face(), Face::PosY);
        assert_eq!(top.cell(), [8, 7, 8]);
        assert_eq!((top.width(), top.height()), (8, 8));
        assert_eq!(top.water_depth(), 4);
        assert_eq!(top.texture(), TextureLayer(WATER.0));
        // The sea bed (the stone top at y = 3 under the water) is meshed, and so are the walls.
        let faces = unit_faces(&mesh);
        let stone = STONE.0;
        let bed_face = Face::PosY.index();
        for x in 8..16 {
            for z in 8..16 {
                assert!(faces.contains(&(bed_face, stone, [x, 3, z])), "bed {x} {z}");
            }
        }
        let wall = |face: Face, block: [i32; 3]| faces.contains(&(face.index(), stone, block));
        assert!(wall(Face::PosX, [7, 5, 10]) && wall(Face::NegX, [16, 5, 10]));
        assert!(wall(Face::PosZ, [10, 5, 7]) && wall(Face::NegZ, [10, 5, 16]));
        // Without the flag water is an opaque block: no bed, no walls, the lid in the opaque stream.
        let opaque = mesh_with(&chunk, &Neighbours::none());
        assert!(opaque.water.is_empty());
        assert!(!unit_faces(&opaque).contains(&(bed_face, stone, [10, 3, 10])));
        assert!(opaque.quad_count() < mesh.quad_count());
    }

    #[test]
    fn a_pool_mesh_has_pinned_quad_counts() {
        let mesh = water_mesh(&pool(), &Neighbours::none());
        // Opaque: the stone lid minus the hole is 4 rectangles around it, plus the bed (1),
        // the four walls (4), the four chunk sides (4), the chunk bottom (1).
        let faces = mesh.face_quads;
        assert_eq!(faces[usize::from(Face::PosY.index())], 4 + 1);
        assert_eq!(faces[usize::from(Face::PosX.index())], 1 + 1);
        assert_eq!(faces[usize::from(Face::NegX.index())], 1 + 1);
        assert_eq!(faces[usize::from(Face::PosZ.index())], 1 + 1);
        assert_eq!(faces[usize::from(Face::NegZ.index())], 1 + 1);
        assert_eq!(faces[usize::from(Face::NegY.index())], 1);
        assert_eq!(mesh.quad_count(), 14);
        assert_eq!(mesh.water.len(), 1);
    }

    #[test]
    fn water_next_to_water_or_rock_has_no_faces() {
        // A chunk of water under open sky: only the top, whatever the neighbours are.
        let sea = filled(WATER);
        let rock = filled(STONE);
        for neighbours in [
            Neighbours::none(),
            next_to(Face::PosX, &sea),
            next_to(Face::NegX, &rock),
            next_to(Face::NegZ, &sea),
            next_to(Face::NegY, &rock),
        ] {
            let mesh = water_mesh(&sea, &neighbours);
            assert_eq!(mesh.quad_count(), 0);
            assert_eq!(mesh.water.len(), 1);
            let top = mesh.water[0];
            assert_eq!((top.face(), top.cell()), (Face::PosY, [0, 31, 0]));
            assert_eq!((top.width(), top.height()), (32, 32));
        }
        // Rock beside water shows its wall, also when the other chunk is missing.
        let beside_water = water_mesh(&rock, &next_to(Face::PosX, &sea));
        assert_eq!(beside_water.face_quads[usize::from(Face::PosX.index())], 1);
        assert!(beside_water.water.is_empty());
        // A water top is hidden under water above.
        let covered = water_mesh(&sea, &next_to(Face::PosY, &sea));
        assert!(covered.water.is_empty());
    }

    #[test]
    fn a_missing_neighbour_hides_water_sides_and_bottom_but_not_the_top() {
        let lone = |x, y, z| {
            let mut chunk = Chunk::new();
            chunk.set(pos(x, y, z), WATER);
            water_mesh(&chunk, &Neighbours::none())
        };
        // In the middle all six faces look at air.
        assert_eq!(lone(10, 10, 10).water.len(), Face::COUNT);
        // On a border the missing chunk hides the side and the bottom, not the top.
        let last = CHUNK_SIZE - 1;
        assert_eq!(lone(0, 10, 10).water.len(), 5);
        assert_eq!(lone(last, 10, 10).water.len(), 5);
        assert_eq!(lone(10, 10, 0).water.len(), 5);
        assert_eq!(lone(10, 0, 10).water.len(), 5);
        assert_eq!(lone(10, last, 10).water.len(), 6);
        // An opaque block keeps all its faces there.
        assert_eq!(build_mesh(&single_block_chunk(0, 0, 0)).quad_count(), 6);
        // A present neighbour of air shows the water side.
        let air = Chunk::new();
        let mut chunk = Chunk::new();
        chunk.set(pos(0, 10, 10), WATER);
        let mesh = water_mesh(&chunk, &next_to(Face::NegX, &air));
        assert_eq!(mesh.water.len(), 6);
    }

    #[test]
    fn water_depth_counts_cells_and_splits_the_top_by_depth() {
        // Stone floor at y <= 6 for x < 16 and y <= 3 for x >= 16, water up to y = 7.
        let mut chunk = Chunk::new();
        fill_box(&mut chunk, 0..16, 0..7, 0..32, STONE);
        fill_box(&mut chunk, 16..32, 0..4, 0..32, STONE);
        fill_box(&mut chunk, 0..16, 7..8, 0..32, WATER);
        fill_box(&mut chunk, 16..32, 4..8, 0..32, WATER);
        let mesh = water_mesh(&chunk, &Neighbours::none());
        let tops = water_quads(&mesh, Face::PosY);
        let mut found: Vec<(u8, u8, u8)> = tops
            .iter()
            .map(|q| (q.cell()[0], q.width(), q.water_depth()))
            .collect();
        found.sort_unstable();
        // Two quads, not one: equal depth is needed to merge. U is x for a top face.
        assert_eq!(found, [(0, 16, 1), (16, 16, 4)]);
        assert!(tops.iter().all(|q| q.height() == 32));
    }

    #[test]
    fn deep_means_water_to_the_bottom_of_what_is_known() {
        let mut column = Chunk::new();
        fill_box(&mut column, 5..6, 0..10, 5..6, WATER);
        let top_depth = |mesh: &ChunkMesh| water_quads(mesh, Face::PosY)[0].water_depth();
        // No chunk below: still water at the bottom, so deep.
        assert_eq!(
            top_depth(&water_mesh(&column, &Neighbours::none())),
            MAX_WATER_DEPTH
        );
        // Rock below: the real depth, ten cells.
        let rock = filled(STONE);
        assert_eq!(
            top_depth(&water_mesh(&column, &next_to(Face::NegY, &rock))),
            10
        );
        // Water below continues the count: 10 + 32.
        let sea = filled(WATER);
        assert_eq!(
            top_depth(&water_mesh(&column, &next_to(Face::NegY, &sea))),
            42
        );
        // A full column over a full chunk of water is 64 cells, capped at the maximum.
        let mut full = Chunk::new();
        fill_box(&mut full, 5..6, 0..32, 5..6, WATER);
        assert_eq!(
            top_depth(&water_mesh(&full, &next_to(Face::NegY, &sea))),
            MAX_WATER_DEPTH
        );
        // A column of 5 over 4 cells of water at the top of the chunk below counts both.
        let mut below = filled(STONE);
        fill_box(&mut below, 5..6, 28..32, 5..6, WATER);
        assert_eq!(
            top_depth(&water_mesh(&column, &next_to(Face::NegY, &below))),
            14
        );
    }

    #[test]
    fn water_quads_pack_in_face_order_and_the_opaque_quads_have_no_depth() {
        let mesh = water_mesh(&pool(), &Neighbours::none());
        assert!(mesh.pack_quads().iter().all(|quad| quad.water_depth() == 0));
        let mut lone = Chunk::new();
        lone.set(pos(10, 10, 10), WATER);
        let mesh = water_mesh(&lone, &Neighbours::none());
        let faces: Vec<u8> = mesh.water.iter().map(|q| q.face_index()).collect();
        assert!(faces.is_sorted());
        assert_eq!(faces, [0, 1, 2, 3, 4, 5]);
        // One water cell in air: depth 1 on every face.
        assert!(mesh.water.iter().all(|q| q.water_depth() == 1));
    }

    #[test]
    fn a_reused_mesh_loses_its_water() {
        let mut mesh = water_mesh(&pool(), &Neighbours::none());
        assert!(!mesh.water.is_empty());
        super::build_mesh_with_neighbours_into(
            &single_block_chunk(3, 3, 3),
            &Neighbours::none(),
            &water_textures(),
            &mut mesh,
        );
        assert!(mesh.water.is_empty());
        let mut sea = filled(WATER);
        sea.set(pos(0, 0, 0), WATER);
        super::build_mesh_with_neighbours_into(
            &sea,
            &Neighbours::none(),
            &water_textures(),
            &mut mesh,
        );
        assert_eq!(mesh.water.len(), 1);
        super::build_mesh_with_neighbours_into(
            &Chunk::new(),
            &Neighbours::none(),
            &water_textures(),
            &mut mesh,
        );
        assert!(mesh.is_empty());
    }

    /// Every unit water face of the mesh as `(face index, block cell)`, sorted.
    fn water_unit_faces(mesh: &ChunkMesh) -> Vec<(u8, [i32; 3])> {
        let mut faces = Vec::new();
        for quad in &mesh.water {
            let face = quad.face();
            let [normal, u, v] = face.axes();
            let cell = quad.cell().map(i32::from);
            for a in 0..i32::from(quad.width()) {
                for b in 0..i32::from(quad.height()) {
                    let mut block = cell;
                    block[u] += a;
                    block[v] += b;
                    debug_assert_eq!(block[normal], cell[normal]);
                    faces.push((face.index(), block));
                }
            }
        }
        faces.sort_unstable();
        faces
    }

    #[test]
    fn water_faces_of_terrain_match_the_rule_and_the_quad_counts_are_printed() {
        let textures = water_textures();
        let mut total_opaque_delta = 0;
        let mut checked = 0;
        for y in 0..4 {
            for seed in 1..4 {
                let chunk = generate_chunk(seed, ChunkPos { x: 0, y, z: 0 }, &TEST_BLOCKS);
                let mesh = water_mesh(&chunk, &Neighbours::none());
                // The rule by hand: a water cell shows a face towards air inside the chunk, and
                // its top where the chunk ends.
                let mut expected = Vec::new();
                for p in LocalPos::all() {
                    if !textures.is_translucent(chunk.get(p)) {
                        continue;
                    }
                    for face in Face::ALL {
                        let shown = match p.offset(face.offset()) {
                            Some(next) => chunk.get(next).is_air(),
                            None => face == Face::PosY,
                        };
                        if shown {
                            let block = [p.x(), p.y(), p.z()].map(i32::from);
                            expected.push((face.index(), block));
                        }
                    }
                }
                expected.sort_unstable();
                assert_eq!(water_unit_faces(&mesh), expected, "seed {seed} layer {y}");
                assert!(mesh.water.len() <= expected.len());
                let plain = mesh_with(&chunk, &Neighbours::none());
                if !mesh.water.is_empty() {
                    checked += 1;
                    total_opaque_delta += mesh.quad_count() as i64 - plain.quad_count() as i64;
                    eprintln!(
                        "seed {seed} layer {y}: opaque {} (water as block {}), water {}",
                        mesh.quad_count(),
                        plain.quad_count(),
                        mesh.water.len()
                    );
                }
            }
        }
        assert!(checked > 0, "no sampled chunk holds water");
        eprintln!("opaque quad delta over {checked} chunks with water: {total_opaque_delta}");
    }
}
