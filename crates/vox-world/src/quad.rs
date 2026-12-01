//! The packed quad: one greedy rectangle of faces in two `u32` words (decision 0018).
//!
//! It exists so a renderer can store and read a quad in 8 bytes instead of four 6-byte vertices
//! and six indices. The layout is fixed here, with named shifts and widths, and
//! [`ChunkQuad::corners`] is the reference unpack that a vertex shader must match.

use crate::mesh::Face;
use crate::registry::TextureLayer;

/// Bits of one cell coordinate: a mesh is 32 cells wide, so 0..=31.
const CELL_BITS: u32 = 5;
/// Bits of a size field, which stores the size minus 1: 1..=32 cells.
const SIZE_BITS: u32 = 5;
/// Bits of the face index, 0..=5.
const FACE_BITS: u32 = 3;
/// Bits of the texture layer: a whole `u16`.
const LAYER_BITS: u32 = 16;

/// Word 0: shift of the cell x coordinate (y and z follow, `CELL_BITS` apart).
const CELL_SHIFT: u32 = 0;
/// Word 0: shift of width - 1.
const WIDTH_SHIFT: u32 = CELL_SHIFT + 3 * CELL_BITS;
/// Word 0: shift of height - 1.
const HEIGHT_SHIFT: u32 = WIDTH_SHIFT + SIZE_BITS;
/// Word 0: shift of the face index.
const FACE_SHIFT: u32 = HEIGHT_SHIFT + SIZE_BITS;
/// Word 1: shift of the texture layer.
const LAYER_SHIFT: u32 = 0;

/// Bits of the water depth (decision 0020): 0..=63 cells. Six of the 16 bits word 1 leaves free.
pub const WATER_DEPTH_BITS: u32 = 6;
/// Word 1: shift of the water depth, right above the texture layer.
const WATER_DEPTH_SHIFT: u32 = LAYER_SHIFT + LAYER_BITS;
/// The largest water depth a quad can carry. It also means "deep": a column that is still
/// water where what is known ends.
pub const MAX_WATER_DEPTH: u8 = ((1u32 << WATER_DEPTH_BITS) - 1) as u8;

const _: () = assert!(FACE_SHIFT + FACE_BITS <= u32::BITS);
const _: () = assert!(LAYER_SHIFT + LAYER_BITS <= u32::BITS);
const _: () = assert!(WATER_DEPTH_SHIFT + WATER_DEPTH_BITS <= u32::BITS);
const _: () = assert!(Face::COUNT <= 1 << FACE_BITS);

/// A mask of `bits` low bits.
const fn mask(bits: u32) -> u32 {
    (1 << bits) - 1
}

/// One merged rectangle of faces, two little-endian `u32` words.
///
/// Word 0: bits 0..15 cell x, y, z of the lowest corner (5 bits each); 15..20 width - 1 along
/// the face's U axis; 20..25 height - 1 along V; 25..28 face index; 28..32 zero.
/// Word 1: bits 0..16 texture layer; 16..22 water depth ([`WATER_DEPTH_BITS`], zero on opaque
/// quads); 22..32 zero. For a positive face the plane lies on the
/// upper side of the cell (+1 on the normal axis), so a plane at 32 needs no sixth bit.
/// U and V are the unsigned axes the mesher walks: +-X use (Z, Y), +-Y use (X, Z), +-Z use (X, Y).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkQuad(pub [u32; 2]);

impl ChunkQuad {
    /// Bytes of one packed quad.
    pub const BYTES: usize = size_of::<[u32; 2]>();

    /// Packs a quad. `cell` is the lowest cell (each 0..32), `width` and `height` are in cells
    /// (1..=32) along the face's U and V axes. Out-of-range input is a caller bug.
    pub const fn new(
        cell: [u8; 3],
        width: u8,
        height: u8,
        face: Face,
        texture: TextureLayer,
    ) -> Self {
        debug_assert!(cell[0] < 32 && cell[1] < 32 && cell[2] < 32);
        debug_assert!(width.wrapping_sub(1) < 32 && height.wrapping_sub(1) < 32);
        let cell_bits = (cell[0] as u32) << CELL_SHIFT
            | (cell[1] as u32) << (CELL_SHIFT + CELL_BITS)
            | (cell[2] as u32) << (CELL_SHIFT + 2 * CELL_BITS);
        let word0 = cell_bits
            | ((width as u32 - 1) & mask(SIZE_BITS)) << WIDTH_SHIFT
            | ((height as u32 - 1) & mask(SIZE_BITS)) << HEIGHT_SHIFT
            | (face.index() as u32) << FACE_SHIFT;
        ChunkQuad([word0, (texture.0 as u32) << LAYER_SHIFT])
    }

    /// The same quad with `depth` water cells under it, `0..=`[`MAX_WATER_DEPTH`].
    pub const fn with_water_depth(self, depth: u8) -> Self {
        debug_assert!(depth <= MAX_WATER_DEPTH);
        let bits = (depth as u32 & mask(WATER_DEPTH_BITS)) << WATER_DEPTH_SHIFT;
        ChunkQuad([self.0[0], self.0[1] | bits])
    }

    /// Water cells under a water quad, `0..=`[`MAX_WATER_DEPTH`]; zero for an opaque quad.
    pub const fn water_depth(self) -> u8 {
        (self.0[1] >> WATER_DEPTH_SHIFT & mask(WATER_DEPTH_BITS)) as u8
    }

    /// The lowest cell of the quad.
    pub const fn cell(self) -> [u8; 3] {
        let word = self.0[0] >> CELL_SHIFT;
        [
            (word & mask(CELL_BITS)) as u8,
            (word >> CELL_BITS & mask(CELL_BITS)) as u8,
            (word >> (2 * CELL_BITS) & mask(CELL_BITS)) as u8,
        ]
    }

    /// Size in cells along the face's U axis, 1..=32.
    pub const fn width(self) -> u8 {
        (self.0[0] >> WIDTH_SHIFT & mask(SIZE_BITS)) as u8 + 1
    }

    /// Size in cells along the face's V axis, 1..=32.
    pub const fn height(self) -> u8 {
        (self.0[0] >> HEIGHT_SHIFT & mask(SIZE_BITS)) as u8 + 1
    }

    /// The face index, see [`Face::index`].
    pub const fn face_index(self) -> u8 {
        (self.0[0] >> FACE_SHIFT & mask(FACE_BITS)) as u8
    }

    /// The face direction. A reserved or out-of-range index (never written by this crate)
    /// reads as the last face.
    pub fn face(self) -> Face {
        Face::ALL[usize::from(self.face_index()).min(Face::COUNT - 1)]
    }

    /// The texture layer.
    pub const fn texture(self) -> TextureLayer {
        TextureLayer((self.0[1] >> LAYER_SHIFT & mask(LAYER_BITS)) as u16)
    }

    /// Reference unpack: the four corners in the winding of the old vertices, each coordinate in
    /// `0..=32` cells. The vertex shader computes the same.
    pub fn corners(self) -> [[u8; 3]; 4] {
        let face = self.face();
        let [normal, u_axis, v_axis] = face.axes();
        let cell = self.cell();
        let mut extent = [1; 3];
        extent[u_axis] = self.width();
        extent[v_axis] = self.height();
        debug_assert!(normal != u_axis && normal != v_axis);
        face.corners()
            .map(|corner| std::array::from_fn(|axis| cell[axis] + corner[axis] * extent[axis]))
    }
}

/// Test oracle: every packed quad of `mesh` unpacks to the vertices, face and layer the mesher
/// wrote, and each quad is 8 bytes.
#[cfg(test)]
pub(crate) fn assert_packs_to_the_same_quads(mesh: &crate::mesh::ChunkMesh) {
    use crate::mesh::VERTICES_PER_QUAD;
    let quads = mesh.pack_quads();
    assert_eq!(quads.len(), mesh.quad_count());
    assert_eq!(quads.len() * ChunkQuad::BYTES, mesh.quad_count() * 8);
    for (quad, vertices) in quads
        .iter()
        .zip(mesh.vertices.chunks_exact(VERTICES_PER_QUAD))
    {
        assert_eq!(
            quad.corners(),
            std::array::from_fn(|i| vertices[i].position)
        );
        assert!(vertices.iter().all(|v| v.face == quad.face_index()));
        assert!(vertices.iter().all(|v| v.texture == quad.texture()));
    }
    // Grouped by face like the mesh.
    let mut counts = [0; Face::COUNT];
    for quad in &quads {
        counts[usize::from(quad.face_index())] += 1;
    }
    assert_eq!(counts, mesh.face_quads);
    let faces: Vec<u8> = quads.iter().map(|quad| quad.face_index()).collect();
    assert!(faces.is_sorted());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::{build_mesh, identity_textures};
    use crate::terrain::TEST_BLOCKS;
    use crate::{BlockId, Chunk, ChunkPos, LocalPos, generate_chunk};

    #[test]
    fn fields_sit_at_the_documented_bits() {
        let quad = ChunkQuad::new([1, 2, 3], 32, 4, Face::NegY, TextureLayer(0xABCD));
        let word0 = 1 | 2 << 5 | 3 << 10 | 31 << 15 | 3 << 20 | 3 << 25;
        assert_eq!(quad.0, [word0, 0xABCD]);
        assert_eq!(quad.cell(), [1, 2, 3]);
        assert_eq!((quad.width(), quad.height()), (32, 4));
        assert_eq!(quad.face(), Face::NegY);
        assert_eq!(quad.texture(), TextureLayer(0xABCD));
    }

    #[test]
    fn extreme_values_round_trip() {
        for face in Face::ALL {
            let quad = ChunkQuad::new([31; 3], 1, 1, face, TextureLayer(u16::MAX));
            assert_eq!((quad.cell(), quad.width(), quad.height()), ([31; 3], 1, 1));
            assert_eq!(
                (quad.face(), quad.texture()),
                (face, TextureLayer(u16::MAX))
            );
        }
        // Reserved bits stay zero.
        let quad = ChunkQuad::new([31; 3], 32, 32, Face::NegZ, TextureLayer(u16::MAX));
        assert_eq!(quad.0[0] >> (FACE_SHIFT + FACE_BITS), 0);
        assert_eq!(quad.0[1] >> LAYER_BITS, 0);
        assert_eq!(quad.water_depth(), 0);
    }

    #[test]
    fn water_depth_sits_in_word_one_above_the_layer() {
        let quad = ChunkQuad::new([1, 2, 3], 4, 5, Face::PosY, TextureLayer(0xABCD));
        let deep = quad.with_water_depth(MAX_WATER_DEPTH);
        assert_eq!(MAX_WATER_DEPTH, 63);
        assert_eq!(deep.0, [quad.0[0], 0xABCD | 63 << 16]);
        assert_eq!(deep.water_depth(), 63);
        // The other fields are untouched, and nothing leaks above bit 22.
        assert_eq!(
            (deep.cell(), deep.width(), deep.height()),
            ([1, 2, 3], 4, 5)
        );
        assert_eq!(deep.texture(), TextureLayer(0xABCD));
        assert_eq!(deep.0[1] >> (WATER_DEPTH_SHIFT + WATER_DEPTH_BITS), 0);
        for depth in 0..=MAX_WATER_DEPTH {
            assert_eq!(quad.with_water_depth(depth).water_depth(), depth);
        }
    }

    #[test]
    fn a_lone_corner_block_packs_to_its_six_faces() {
        let mut chunk = Chunk::new();
        let corner = LocalPos::new(31, 31, 31).expect("in range");
        chunk.set(corner, BlockId(7));
        let mesh = build_mesh(&chunk, &identity_textures());
        assert_packs_to_the_same_quads(&mesh);
        assert_eq!(mesh.pack_quads().len(), Face::COUNT);
    }

    #[test]
    fn chunk_meshes_pack_to_the_same_quads() {
        let mut checkerboard = Chunk::new();
        for pos in LocalPos::all() {
            if (pos.x() + pos.y() + pos.z()) % 2 == 0 {
                checkerboard.set(pos, BlockId(1));
            }
        }
        assert_packs_to_the_same_quads(&build_mesh(&checkerboard, &identity_textures()));
        for y in -2..2 {
            let chunk = generate_chunk(1, ChunkPos { x: 3, y, z: -5 }, &TEST_BLOCKS);
            assert_packs_to_the_same_quads(&build_mesh(&chunk, &identity_textures()));
        }
    }
}
