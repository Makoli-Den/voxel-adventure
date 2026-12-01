//! The `Frame` uniform block of shader packs (decision 0021, point 3) as bytes, and the
//! camera-relative matrices it holds: the inverse camera matrix and the sun's shadow matrix.
//!
//! Pure math and byte packing with no graphics API, so it is unit tested.

use glam::dcamera::rh::proj::vulkan::orthographic;
use glam::dcamera::rh::view::look_at_mat4;
use glam::{DMat4, DVec3, Mat4, Vec3};

use crate::chunk_push::write_floats;
use crate::interface::pack::{
    CAMERA_OFFSET, CAMERA_WRAP, DEPTH_OFFSET, FOG_COLOR_OFFSET, FOG_OFFSET, FRAME_SIZE,
    INVERSE_VIEW_PROJECTION_OFFSET, LIGHT_VIEW_PROJECTION_OFFSET, RESOLUTION_OFFSET, SUN_OFFSET,
    TIME_OFFSET, TIME_WRAP, VIEW_PROJECTION_OFFSET,
};
use crate::{CameraView, DepthMode, Fog, Sun};

/// Bytes of the whole block.
pub(crate) const FRAME_BYTES: usize = FRAME_SIZE as usize;

/// Above this `|y|` the sun counts as straight up or down, and the shadow view takes +Z as its
/// up axis instead of +Y (which would be parallel to the view direction).
const STEEP_SUN: f64 = 0.99;

/// Everything one frame's block is built from.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FrameValues {
    pub(crate) camera: CameraView,
    pub(crate) sun: Sun,
    pub(crate) fog: Fog,
    pub(crate) depth_mode: DepthMode,
    /// The drawn image's width and height in pixels.
    pub(crate) resolution: [u32; 2],
    /// Seconds since the renderer started.
    pub(crate) seconds: f64,
    /// Seconds between the last two frames.
    pub(crate) frame_time: f32,
    /// The sun's matrix, from [`light_view_projection`] (identity without a shadow stage).
    pub(crate) light_view_projection: [[f32; 4]; 4],
}

/// The block for one frame, laid out as `crate::interface::pack` describes, little-endian.
// HOT PATH: runs once per frame while a pack is active; one 4x4 inverse and 76 floats written
// into a stack array.
pub(crate) fn frame_bytes(values: &FrameValues) -> [u8; FRAME_BYTES] {
    let mut bytes = [0; FRAME_BYTES];
    let camera = &values.camera;
    let mut write = |offset: u32, floats: &[f32]| {
        write_floats(&mut bytes[offset as usize..], floats.iter().copied());
    };
    write(
        VIEW_PROJECTION_OFFSET,
        camera.view_projection.as_flattened(),
    );
    write(
        INVERSE_VIEW_PROJECTION_OFFSET,
        inverse(&camera.view_projection).as_flattened(),
    );
    write(
        LIGHT_VIEW_PROJECTION_OFFSET,
        values.light_view_projection.as_flattened(),
    );
    let wrapped = camera
        .position
        .map(|axis| f64::from(axis).rem_euclid(CAMERA_WRAP) as f32);
    write(CAMERA_OFFSET, &[wrapped[0], wrapped[1], wrapped[2], 0.0]);
    let [x, y, z] = sun_direction(values.sun.direction).as_vec3().to_array();
    write(SUN_OFFSET, &[x, y, z, values.sun.time_of_day]);
    let [width, height] = values.resolution.map(|side| side as f32);
    write(
        RESOLUTION_OFFSET,
        &[width, height, 1.0 / width, 1.0 / height],
    );
    write(FOG_OFFSET, &values.fog.push_values());
    write(FOG_COLOR_OFFSET, &values.fog.color_values());
    let seconds = values.seconds.rem_euclid(TIME_WRAP) as f32;
    write(TIME_OFFSET, &[seconds, values.frame_time, 0.0, 0.0]);
    let near = near_plane(&camera.view_projection, values.depth_mode);
    let reversed = match values.depth_mode {
        DepthMode::Standard => 0.0,
        DepthMode::Reversed => 1.0,
    };
    write(DEPTH_OFFSET, &[near, reversed, 0.0, 0.0]);
    bytes
}

/// The inverse of `matrix` (column-major), all zeros if it has none.
fn inverse(matrix: &[[f32; 4]; 4]) -> [[f32; 4]; 4] {
    let matrix = Mat4::from_cols_array_2d(matrix);
    if matrix.determinant() == 0.0 {
        return [[0.0; 4]; 4];
    }
    matrix.inverse().to_cols_array_2d()
}

/// The near plane in blocks of a perspective `view_projection` built around the origin, as
/// [`CameraView::view_projection`] is; 0 if the matrix is not one.
///
/// Its depth row is `a * v` with `b` in the last column and its `w` row `-v` (`v` the view's
/// back axis), so at distance `d` the depth is `-a + b / d`; the near plane is where that
/// equals the near depth of `mode`.
fn near_plane(view_projection: &[[f32; 4]; 4], mode: DepthMode) -> f32 {
    let row = |r: usize| {
        Vec3::new(
            view_projection[0][r],
            view_projection[1][r],
            view_projection[2][r],
        )
    };
    let a = -row(2).dot(row(3));
    let b = view_projection[3][2];
    let near_depth = match mode {
        DepthMode::Standard => 0.0,
        DepthMode::Reversed => 1.0,
    };
    let near = b / (near_depth + a);
    if near.is_finite() && near > 0.0 {
        near
    } else {
        0.0
    }
}

/// `direction` as a unit vector, straight up if it is zero or not finite.
fn sun_direction(direction: [f32; 3]) -> DVec3 {
    DVec3::from_array(direction.map(f64::from))
        .try_normalize()
        .unwrap_or(DVec3::Y)
}

/// The sun's matrix for a shadow map of `resolution` texels covering `distance` blocks around
/// the camera at `camera_position` (decision 0021, point 6): it maps a camera-relative position
/// to the map's clip space, depth 0 towards the sun and 1 away from it, for points from
/// `distance` blocks towards the sun to `distance` blocks away from it.
///
/// The map's centre is snapped to whole texels in the sun's view, computed in `f64` from the
/// world position, so a moving camera does not make shadow edges shimmer: a fixed world point
/// keeps its texel.
pub(crate) fn light_view_projection(
    camera_position: [f32; 3],
    sun: [f32; 3],
    distance: f32,
    resolution: u32,
) -> [[f32; 4]; 4] {
    let towards_sun = sun_direction(sun);
    let up = if towards_sun.y.abs() > STEEP_SUN {
        DVec3::Z
    } else {
        DVec3::Y
    };
    let view = look_at_mat4(DVec3::ZERO, -towards_sun, up);
    let camera = view.transform_point3(DVec3::from_array(camera_position.map(f64::from)));
    let texel = f64::from(distance) / f64::from(resolution);
    let snapped = DVec3::new(
        (camera.x / texel).floor() * texel,
        (camera.y / texel).floor() * texel,
        camera.z,
    );
    // Camera-relative point q lies at view(q) + camera in the sun's view; the map is centred
    // on `snapped`, so it is moved by `camera - snapped`, a fraction of a texel.
    let shift = DMat4::from_translation(camera - snapped);
    let half = f64::from(distance) / 2.0;
    let depth = f64::from(distance);
    let projection = orthographic(-half, half, -half, half, -depth, depth);
    (projection * shift * view).as_mat4().to_cols_array_2d()
}

#[cfg(test)]
mod tests {
    use glam::Vec4;
    use glam::camera::rh::proj::vulkan::{perspective, perspective_infinite_reverse};

    use super::*;

    fn read_floats(bytes: &[u8], offset: u32, count: usize) -> Vec<f32> {
        bytes[offset as usize..]
            .chunks_exact(4)
            .take(count)
            .map(|chunk| f32::from_le_bytes(chunk.try_into().unwrap()))
            .collect()
    }

    fn camera(view_projection: Mat4, position: [f32; 3]) -> CameraView {
        CameraView {
            view_projection: view_projection.to_cols_array_2d(),
            position,
        }
    }

    fn values(camera: CameraView, depth_mode: DepthMode) -> FrameValues {
        FrameValues {
            camera,
            sun: Sun::NOON,
            fog: Fog::OFF,
            depth_mode,
            resolution: [1_280, 720],
            seconds: 3_605.5,
            frame_time: 0.011,
            light_view_projection: Mat4::IDENTITY.to_cols_array_2d(),
        }
    }

    fn look(forward: Vec3) -> Mat4 {
        glam::camera::rh::view::look_at_mat4(Vec3::ZERO, forward, Vec3::Y)
    }

    #[test]
    fn the_near_plane_is_read_back_from_every_projection_the_game_builds() {
        let (fov, aspect, near, far) = (1.2, 16.0 / 9.0, 0.1, 2_000.0);
        let forward = Vec3::new(0.3, -0.4, -0.8).normalize();
        let standard = perspective(fov, aspect, near, far) * look(forward);
        let reversed = perspective(fov, aspect, far, near) * look(forward);
        let infinite = perspective_infinite_reverse(fov, aspect, near) * look(forward);
        let read = |m: Mat4, mode| near_plane(&m.to_cols_array_2d(), mode);
        assert!((read(standard, DepthMode::Standard) - near).abs() < 1e-5);
        assert!((read(reversed, DepthMode::Reversed) - near).abs() < 1e-5);
        assert!((read(infinite, DepthMode::Reversed) - near).abs() < 1e-5);
        assert_eq!(read(Mat4::IDENTITY, DepthMode::Standard), 0.0);
    }

    #[test]
    fn the_block_holds_the_documented_values() {
        let projection = perspective(1.0, 1.0, 2_000.0, 0.5) * look(-Vec3::Z);
        let bytes = frame_bytes(&values(
            camera(projection, [-1.0, 4_100.0, 3.5]),
            DepthMode::Reversed,
        ));
        assert_eq!(
            read_floats(&bytes, CAMERA_OFFSET, 4),
            [4_095.0, 4.0, 3.5, 0.0]
        );
        assert_eq!(read_floats(&bytes, SUN_OFFSET, 4), [0.0, 1.0, 0.0, 0.5]);
        assert_eq!(
            read_floats(&bytes, RESOLUTION_OFFSET, 4),
            [1_280.0, 720.0, 1.0 / 1_280.0, 1.0 / 720.0]
        );
        let time = read_floats(&bytes, TIME_OFFSET, 2);
        assert!((time[0] - 5.5).abs() < 1e-4 && time[1] == 0.011);
        let depth = read_floats(&bytes, DEPTH_OFFSET, 2);
        assert!((depth[0] - 0.5).abs() < 1e-5 && depth[1] == 1.0);
        assert_eq!(read_floats(&bytes, FOG_COLOR_OFFSET, 4)[3], 1.0);
        // The inverse maps a clip-space point back to the camera-relative position.
        let inverse =
            Mat4::from_cols_slice(&read_floats(&bytes, INVERSE_VIEW_PROJECTION_OFFSET, 16));
        let point = Vec4::new(2.0, -3.0, -40.0, 1.0);
        let back = inverse * (projection * point);
        assert!((back / back.w - point).length() < 1e-3, "{back}");
    }

    #[test]
    fn a_broken_sun_points_straight_up() {
        assert_eq!(sun_direction([0.0; 3]), DVec3::Y);
        assert_eq!(sun_direction([f32::NAN, 1.0, 0.0]), DVec3::Y);
        assert!((sun_direction([3.0, 4.0, 0.0]) - DVec3::new(0.6, 0.8, 0.0)).length() < 1e-12);
    }

    /// Where the world point `point` lands in the shadow map seen from `camera`, in texels.
    fn texel_of(point: DVec3, camera: [f32; 3], sun: [f32; 3]) -> glam::Vec2 {
        let (distance, resolution) = (128.0, 2_048);
        let matrix =
            Mat4::from_cols_array_2d(&light_view_projection(camera, sun, distance, resolution));
        let relative = (point - DVec3::from_array(camera.map(f64::from))).as_vec3();
        let clip = matrix * relative.extend(1.0);
        (clip.truncate().truncate() * 0.5 + 0.5) * resolution as f32
    }

    #[test]
    fn a_fixed_point_keeps_its_shadow_texel_while_the_camera_moves() {
        let sun = [0.4, 0.8, 0.2];
        let point = DVec3::new(100_003.3, 70.2, -50_011.7);
        let start = texel_of(point, [100_000.0, 64.0, -50_000.0], sun);
        for step in [0.01, 0.37, 1.0, 5.25] {
            let moved = texel_of(
                point,
                [100_000.0 + step, 64.0 + step, -50_000.0 - step],
                sun,
            );
            let shift = moved - start;
            // Whole texels only (the map moves in texel steps), up to f32 rounding.
            assert!((shift - shift.round()).length() < 0.02, "{step}: {shift}");
        }
    }

    #[test]
    fn the_shadow_map_covers_the_distance_around_the_camera_and_faces_the_sun() {
        let camera_position = [10.0, 64.0, 10.0];
        let matrix = Mat4::from_cols_array_2d(&light_view_projection(
            camera_position,
            [0.0, 1.0, 0.0],
            128.0,
            1_024,
        ));
        let clip = |p: Vec3| matrix * p.extend(1.0);
        // The camera is in the middle, a point 60 blocks away on X is still inside.
        assert!(clip(Vec3::ZERO).truncate().truncate().length() < 0.01);
        assert!(clip(Vec3::new(60.0, 0.0, 0.0)).x.abs() < 1.0);
        assert!(clip(Vec3::new(70.0, 0.0, 0.0)).x.abs() > 1.0);
        // Higher (nearer the sun overhead) is nearer depth 0.
        assert!(clip(Vec3::new(0.0, 50.0, 0.0)).z < clip(Vec3::new(0.0, -50.0, 0.0)).z);
        assert!((0.0..=1.0).contains(&clip(Vec3::new(0.0, 120.0, 0.0)).z));
    }
}
