//! The box a tile mesh occupies, the one the frustum test and the per-direction culling use
//! (decision 0015, (c)).
//!
//! A mesh of a tile of level `k` is made of cells of [`cell_extent`]`(k)` blocks per axis: its
//! vertex positions count cells (`0..=32` per axis) and the vertex shader multiplies them by the
//! cell size of the draw entry, axis by axis. On X and Z the box is the whole tile, 32 cells
//! ([`TilePos::extent`] blocks). On Y it is the mesh's own height, taken once at upload from
//! its quads' corners ([`MeshHeight`]): terrain fills only a thin band of a 512-block tile, and a
//! tile box that tall would pass the frustum test (and draw its tops from below) far more
//! often than the terrain it holds. Level 0 (chunks) uses the same rule, so a chunk's box is
//! as tall as its faces too. Pure math with no graphics API, so it is unit tested.

use vox_world::{CHUNK_SIZE, ChunkQuad, TilePos, cell_extent};

use crate::view::CameraView;

/// The lowest and highest corner `y` of a mesh, in cells of its tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MeshHeight {
    /// The lowest corner `y`, in cells.
    low: u8,
    /// The highest corner `y`, in cells.
    high: u8,
}

impl MeshHeight {
    /// The height of a mesh made of `quads`, or `None` without quads (nothing to draw). The
    /// corners come from [`ChunkQuad::corners`], the arithmetic the vertex shader repeats.
    pub(crate) fn of(quads: &[ChunkQuad]) -> Option<Self> {
        // HOT PATH: runs for every mesh upload; one linear pass, cheap next to the copy.
        let mut heights = quads
            .iter()
            .flat_map(|quad| quad.corners().map(|corner| corner[1]));
        let first = heights.next()?;
        Some(heights.fold(
            Self {
                low: first,
                high: first,
            },
            |range, y| Self {
                low: range.low.min(y),
                high: range.high.max(y),
            },
        ))
    }
}

/// The cell size of `tile` in blocks per axis `[x, y, z]`, as the `f32`s the vertex shader
/// multiplies by. Exact: cell sizes are small powers of two.
pub(crate) fn cell_extent_f32(tile: TilePos) -> [f32; 3] {
    cell_extent(tile.level()).map(|blocks| blocks as f32)
}

/// The box of a mesh of `tile` with `height`, relative to the camera, as `(min, max)`:
/// `relative_origin` is the tile's origin relative to the camera, rounded once to `f32`, the
/// value the vertex shader adds the scaled positions to. Every bound is computed the way the
/// shader computes a vertex on it (origin plus cells times cell size), so rounding cannot move
/// a face out of the box.
// HOT PATH: runs for every mesh every frame; a few multiplications and additions.
pub(crate) fn tile_box(
    relative_origin: [f32; 3],
    tile: TilePos,
    height: MeshHeight,
) -> ([f32; 3], [f32; 3]) {
    let [cell_x, cell_y, cell_z] = cell_extent_f32(tile);
    let cells = CHUNK_SIZE as f32;
    let [x, y, z] = relative_origin;
    let low = f32::from(height.low) * cell_y;
    let high = f32::from(height.high) * cell_y;
    (
        [x, y + low, z],
        [x + cells * cell_x, y + high, z + cells * cell_z],
    )
}

/// Where one mesh is drawn this frame, everything relative to the camera: what the renderer
/// writes into the draw entry (`origin`, `cell`) and the box it tests (`min`, `max`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placement {
    /// The lowest corner of the mesh's box.
    pub(crate) min: [f32; 3],
    /// The highest corner of the mesh's box.
    pub(crate) max: [f32; 3],
    /// The tile's origin, rounded once to `f32`: the entry's `origin.xyz`.
    pub(crate) origin: [f32; 3],
    /// The tile's cell size in blocks per axis: the entry's `cell.xyz`.
    pub(crate) cell: [f32; 3],
}

impl Placement {
    /// The squared distance from the camera (the origin) to the centre of the box, the key the
    /// water draws are sorted by (decision 0020, point 5).
    // HOT PATH: runs for every mesh with water in view every frame; a few multiply-adds.
    pub(crate) fn distance_squared(&self) -> f32 {
        (0..self.min.len())
            .map(|axis| {
                let centre = (self.min[axis] + self.max[axis]) / 2.0;
                centre * centre
            })
            .sum()
    }
}

/// The placement of the mesh of `tile` with `height` as seen from `camera`. The only place
/// the renderer's per-mesh code derives origin, cell size and box, so they always agree.
// HOT PATH: runs for every mesh every frame; three subtractions in f64 and the box math.
pub(crate) fn placement(camera: &CameraView, tile: TilePos, height: MeshHeight) -> Placement {
    let origin = camera.relative(tile.origin());
    let (min, max) = tile_box(origin, tile, height);
    Placement {
        min,
        max,
        origin,
        cell: cell_extent_f32(tile),
    }
}

/// The height of a mesh that reaches from the bottom to the top of its tile: a whole chunk's
/// cube at level 0. For tests that need a box without a real mesh.
#[cfg(test)]
pub(crate) const FULL_HEIGHT: MeshHeight = MeshHeight {
    low: 0,
    high: CHUNK_SIZE as u8,
};

#[cfg(test)]
mod tests {
    use vox_world::{ChunkPos, Face, MAX_LOD_LEVEL, TextureLayer};

    use super::*;

    fn quad(y: u8, height: u8, face: Face) -> ChunkQuad {
        ChunkQuad::new([3, y, 7], 2, height, face, TextureLayer(0))
    }

    #[test]
    fn the_height_is_the_lowest_and_highest_corner_y() {
        // A top face lies on the upper side of its cell; a side spans its height in y.
        let quads = [quad(12, 1, Face::PosY), quad(9, 3, Face::PosX)];
        assert_eq!(
            MeshHeight::of(&quads),
            Some(MeshHeight { low: 9, high: 13 })
        );
        assert_eq!(
            MeshHeight::of(&[quad(4, 1, Face::NegY)]),
            Some(MeshHeight { low: 4, high: 4 })
        );
        assert_eq!(MeshHeight::of(&[]), None);
    }

    #[test]
    fn a_chunk_box_is_the_chunk_on_x_and_z_and_its_faces_on_y() {
        let tile = TilePos::chunk(ChunkPos::new(1, 0, -2));
        let height = MeshHeight { low: 8, high: 24 };
        let (min, max) = tile_box([-16.0, -60.0, 4.0], tile, height);
        assert_eq!(min, [-16.0, -52.0, 4.0]);
        assert_eq!(max, [16.0, -36.0, 36.0]);
    }

    #[test]
    fn every_level_spans_its_extent_in_blocks() {
        for level in 0..=MAX_LOD_LEVEL {
            let tile = TilePos::new(level, ChunkPos::new(-3, -1, 2));
            let (min, max) = tile_box([0.0; 3], tile, FULL_HEIGHT);
            let extent = tile.extent() as f32;
            let height = tile.height() as f32;
            assert_eq!(min, [0.0; 3], "level {level}");
            assert_eq!(max, [extent, height, extent], "level {level}");
            let wide = (1 << level) as f32;
            assert_eq!(cell_extent_f32(tile)[0], wide);
            assert_eq!(cell_extent_f32(tile)[2], wide);
        }
        // Hand-computed: level 7 is 32 cells of 128 blocks on X and Z and of 2 blocks on Y.
        let coarsest = TilePos::new(MAX_LOD_LEVEL, ChunkPos::ORIGIN);
        assert_eq!(
            tile_box([0.0; 3], coarsest, FULL_HEIGHT).1,
            [4096.0, 64.0, 4096.0]
        );
    }

    #[test]
    fn a_level_2_tile_at_negative_coordinates_lies_where_its_cells_are() {
        // Level 2: cells of 4 x 2 x 4 blocks, tiles of 128 x 64 x 128. Tile (-1, -1, -2)
        // starts at block (-128, -64, -256); a mesh from cell row 30 to 32 spans blocks
        // -4..0 in y.
        let tile = TilePos::new(2, ChunkPos::new(-1, -1, -2));
        assert_eq!(tile.origin(), [-128, -64, -256]);
        let camera = CameraView {
            position: [10.0, 20.0, -30.0],
            ..CameraView::IDENTITY
        };
        let origin = camera.relative(tile.origin());
        let (min, max) = tile_box(origin, tile, MeshHeight { low: 30, high: 32 });
        assert_eq!(min, [-138.0, -24.0, -226.0]);
        assert_eq!(max, [-10.0, -20.0, -98.0]);
    }

    #[test]
    fn a_level_2_placement_wires_origin_cell_height_and_box_together() {
        // Level 2: cells of 4 x 2 x 4 blocks, tiles of 128 x 64 x 128. Tile (-1, -1, -2)
        // starts at block (-128, -64, -256); the camera at (10.5, 20, -30) sees it at
        // (-138.5, -84, -226). Mesh rows 30 to 32 are blocks 60 to 64 up from the origin.
        let tile = TilePos::new(2, ChunkPos::new(-1, -1, -2));
        let camera = CameraView {
            position: [10.5, 20.0, -30.0],
            ..CameraView::IDENTITY
        };
        let placed = placement(&camera, tile, MeshHeight { low: 30, high: 32 });
        assert_eq!(
            placed,
            Placement {
                min: [-138.5, -24.0, -226.0],
                max: [-10.5, -20.0, -98.0],
                origin: [-138.5, -84.0, -226.0],
                cell: [4.0, 2.0, 4.0],
            }
        );
    }

    #[test]
    fn the_sort_distance_is_that_of_the_box_centre() {
        let placed = Placement {
            min: [-2.0, 10.0, 4.0],
            max: [2.0, 14.0, 8.0],
            origin: [-2.0, 0.0, 4.0],
            cell: [1.0; 3],
        };
        // Centre (0, 12, 6).
        assert_eq!(placed.distance_squared(), 180.0);
    }

    #[test]
    fn the_box_holds_every_vertex_where_the_shader_puts_it() {
        // The shader computes origin + position * cell in f32; so does the box, for the
        // extreme positions, at an origin that does not round evenly.
        let origin = [-1234.567_f32, 89.123, 4567.891];
        for level in 0..=MAX_LOD_LEVEL {
            let tile = TilePos::new(level, ChunkPos::ORIGIN);
            let cell = cell_extent_f32(tile);
            let height = MeshHeight { low: 3, high: 29 };
            let (min, max) = tile_box(origin, tile, height);
            let place = |axis: usize, cells: u8| origin[axis] + f32::from(cells) * cell[axis];
            let side = CHUNK_SIZE as u8;
            assert_eq!([place(0, 0), place(1, 3), place(2, 0)], min);
            assert_eq!([place(0, side), place(1, 29), place(2, side)], max);
        }
    }
}
