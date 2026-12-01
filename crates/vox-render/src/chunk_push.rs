//! The chunk pipeline's push constants as bytes, laid out as `crate::interface::chunk`
//! describes: the whole block once per frame.
//!
//! Pure byte packing with no graphics API, so the layout is unit tested.

use crate::interface::chunk::{FOG_COLOR_OFFSET, FOG_OFFSET, PUSH_CONSTANT_SIZE};

/// Bytes of the whole block, pushed once per frame.
pub(crate) const FRAME_BYTES: usize = PUSH_CONSTANT_SIZE as usize;

/// The whole block for one frame: the camera-relative view-projection, the fog `vec4`
/// (`crate::Fog::push_values`) and the fog colour. Each float little-endian, matrix columns
/// one after another.
// HOT PATH: runs once per frame; 24 floats written into a stack array.
pub(crate) fn frame_bytes(
    view_projection: &[[f32; 4]; 4],
    fog: [f32; 4],
    fog_color: [f32; 4],
) -> [u8; FRAME_BYTES] {
    let mut bytes = [0; FRAME_BYTES];
    write_floats(&mut bytes, view_projection.iter().flatten().copied());
    write_floats(&mut bytes[FOG_OFFSET as usize..], fog);
    write_floats(&mut bytes[FOG_COLOR_OFFSET as usize..], fog_color);
    bytes
}

/// Writes `floats` little-endian into `bytes`, four bytes each, as far as both reach.
pub(crate) fn write_floats(bytes: &mut [u8], floats: impl IntoIterator<Item = f32>) {
    for (chunk, value) in bytes.chunks_exact_mut(size_of::<f32>()).zip(floats) {
        chunk.copy_from_slice(&value.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDENTITY: [[f32; 4]; 4] = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];

    /// The four floats at byte `offset`.
    fn vec4_at(bytes: &[u8], offset: usize) -> [f32; 4] {
        std::array::from_fn(|i| {
            let start = offset + i * 4;
            f32::from_le_bytes(bytes[start..start + 4].try_into().unwrap())
        })
    }

    #[test]
    fn the_frame_push_fills_the_whole_block() {
        assert_eq!(FRAME_BYTES, 96);
    }

    #[test]
    fn the_frame_push_is_the_matrix_columns_then_fog_and_colour() {
        let mut matrix = IDENTITY;
        matrix[3][0] = 2.0; // translation x, first value of the last column
        let fog = [100.0, 300.0, 0.005, 0.0];
        let color = [0.25, 0.5, 0.75, 1.0];
        let bytes = frame_bytes(&matrix, fog, color);
        assert_eq!(vec4_at(&bytes, 0), [1.0, 0.0, 0.0, 0.0]);
        assert_eq!(vec4_at(&bytes, 48), [2.0, 0.0, 0.0, 1.0]);
        assert_eq!(vec4_at(&bytes, 64), fog);
        assert_eq!(vec4_at(&bytes, 80), color);
    }

    #[test]
    fn pushes_are_little_endian() {
        let bytes = frame_bytes(&IDENTITY, [0.0; 4], [0.0; 4]);
        // 1.0 is 0x3F80_0000; little-endian puts the low byte first.
        assert_eq!(bytes[..4], [0x00, 0x00, 0x80, 0x3F]);
    }
}
