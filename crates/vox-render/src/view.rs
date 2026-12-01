//! What the renderer is told about the viewer: the camera ([`CameraView`]) and the fog
//! ([`Fog`]), and the camera-relative math built on them.
//!
//! Everything is drawn relative to the camera (decision 0015): the renderer subtracts the
//! camera position from each chunk origin on the CPU, and the camera's matrix has no
//! translation. The GPU then only sees small numbers, so `f32` keeps sub-block precision
//! however far the camera travels from the world origin, and vertices never wobble against
//! each other. Pure math with no graphics API, so it is unit tested.
//!
//! The matrix comes without translation from the caller instead of being derived here as
//! `view_projection * translation(position)` from a full matrix: in a full `f32` matrix the
//! translation column holds products of the position, rounded to its precision, and the
//! projection's small depth term (about `-near`) drowns in that rounding, so the far plane
//! would move by a quarter at a million blocks (625 instead of 500 in a test below). A matrix
//! built around the origin has nothing to cancel.

/// The camera a frame is drawn from, as [`crate::Renderer::set_camera`] takes it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraView {
    /// The combined view-projection matrix **of the camera placed at the world origin**
    /// (rotation and projection only, no translation), column-major, exactly
    /// `glam::Mat4::to_cols_array_2d()`. It maps an offset from [`Self::position`] in
    /// blocks to Vulkan clip space (Y down, depth 0..1), for example
    /// `projection * look_at(Vec3::ZERO, forward, Vec3::Y)`.
    ///
    /// The depth runs the way [`crate::Renderer::depth_mode`] says: with
    /// [`crate::DepthMode::Standard`] the near plane maps to depth 0 and the far plane to 1;
    /// with [`crate::DepthMode::Reversed`] the near plane maps to **1** and the far plane to
    /// **0**, which is the same perspective built with near and far swapped (glam:
    /// `perspective(fov, aspect, far, near)`). With a matrix of the other mode the depth
    /// test keeps the farthest face instead of the nearest.
    pub view_projection: [[f32; 4]; 4],
    /// Where the eye is, in blocks: the point offsets for [`Self::view_projection`] are
    /// taken from, and the point fog distances are measured from.
    ///
    /// `f32`, the type the game keeps its camera in: a wider type here would promise a
    /// precision the caller does not have. The renderer computes every difference to a
    /// chunk origin (whole blocks) in `f64`, so the only rounding is that of this position
    /// itself (1/128 block at 65,536 blocks from the origin). That rounding moves the whole
    /// picture by the same tiny amount, it does not move vertices against each other.
    pub position: [f32; 3],
}

impl CameraView {
    /// The view before the first [`crate::Renderer::set_camera`]: the identity matrix at the
    /// world origin.
    pub(crate) const IDENTITY: Self = Self {
        view_projection: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ],
        position: [0.0; 3],
    };

    /// Where the world point `point` (whole blocks, such as a chunk origin) lies relative
    /// to the camera, in blocks. The difference is exact in `f64` and rounded once to `f32`.
    // HOT PATH: runs for every chunk every frame; three subtractions.
    pub(crate) fn relative(&self, point: [i32; 3]) -> [f32; 3] {
        std::array::from_fn(|axis| (f64::from(point[axis]) - f64::from(self.position[axis])) as f32)
    }
}

/// Distance fog, as [`crate::Renderer::set_fog`] takes it: faces fade into [`Self::color`]
/// with the straight-line distance from the camera, in blocks. The renderer also clears the
/// background with that colour, so a fully fogged face looks exactly like what is behind it.
/// Two parts combine:
///
/// - **Edge fade:** `edge = smoothstep(start, end, distance)`, none before [`Self::start`],
///   all of it from [`Self::end`] on. It hides where the drawn terrain ends.
/// - **Haze:** `haze = 1 - exp2(-(distance / haze_half_distance)^2)`, half the colour at
///   [`Self::haze_half_distance`]. It depends on the distance only, not on the horizon.
///
/// The fraction of the colour replaced by the fog colour is `1 - (1 - haze) * (1 - edge)`.
///
/// ```
/// use vox_render::Fog;
///
/// let fog = Fog { start: 100.0, end: 200.0, haze_half_distance: 0.0, color: Fog::SKY_COLOR };
/// assert!(fog.is_enabled());
/// assert!(!Fog::OFF.is_enabled());
/// assert!(!Fog { start: 200.0, end: 100.0, ..Fog::OFF }.is_enabled());
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fog {
    /// Where the fog begins, in blocks from the camera.
    pub start: f32,
    /// Where the fog is complete, in blocks from the camera. Fog is off unless this is
    /// greater than [`Self::start`].
    pub end: f32,
    /// Where the haze hides half of a colour, in blocks from the camera. No haze unless this
    /// is a positive finite number whose `1 / haze_half_distance^2` is a positive finite
    /// number too. Independent of the edge fade: haze alone is allowed.
    pub haze_half_distance: f32,
    /// The colour faces fade into and the background is cleared with, linear RGB from 0 to 1.
    pub color: [f32; 3],
}

impl Fog {
    /// The light blue of the open sky: the colour of [`Self::OFF`], for a fog seen from the
    /// air.
    pub const SKY_COLOR: [f32; 3] = [0.53, 0.81, 0.92];

    /// No fog, in front of the sky: the renderer's state until [`crate::Renderer::set_fog`]
    /// is called.
    pub const OFF: Self = Self {
        start: 0.0,
        end: 0.0,
        haze_half_distance: 0.0,
        color: Self::SKY_COLOR,
    };

    /// Whether the edge fade does anything: both distances are finite numbers and `end` lies
    /// beyond `start` by a span whose inverse is finite too (the shader multiplies by it).
    pub fn is_enabled(&self) -> bool {
        let span = self.end - self.start;
        span > 0.0 && span.is_finite() && span.recip().is_finite() && self.start.is_finite()
    }

    /// The fog `vec4` of the chunk push constants (`crate::interface::chunk`): start, end,
    /// `1 / (end - start)` (all three 0 when the edge fade is off) and
    /// `1 / haze_half_distance^2` (0 when there is no haze).
    pub(crate) fn push_values(&self) -> [f32; 4] {
        let haze = self.haze_inverse_square();
        if !self.is_enabled() {
            return [0.0, 0.0, 0.0, haze];
        }
        [self.start, self.end, (self.end - self.start).recip(), haze]
    }

    /// The fog colour `vec4` of the chunk push constants and the colour clear value: the same
    /// value, so fully fogged pixels equal the background. Alpha is 1, which the water's
    /// blend relies on to keep the image opaque.
    pub(crate) fn color_values(&self) -> [f32; 4] {
        let [r, g, b] = self.color;
        [r, g, b, 1.0]
    }

    /// `1 / haze_half_distance^2`, or 0 when that is not a positive finite number.
    fn haze_inverse_square(&self) -> f32 {
        let inverse = (self.haze_half_distance * self.haze_half_distance).recip();
        let valid = self.haze_half_distance > 0.0 && inverse.is_finite() && inverse > 0.0;
        if valid { inverse } else { 0.0 }
    }

    /// The fraction of a colour the built-in `chunk.frag` replaces by the fog colour at `distance`
    /// blocks from the camera, from 0 (none) to 1 (all), so callers can check their fog
    /// without a GPU.
    ///
    /// ```
    /// use vox_render::Fog;
    ///
    /// let fog = Fog { start: 100.0, end: 200.0, haze_half_distance: 1000.0, ..Fog::OFF };
    /// assert_eq!(fog.amount(0.0), 0.0);
    /// assert_eq!(fog.amount(200.0), 1.0);
    /// ```
    pub fn amount(&self, distance: f32) -> f32 {
        fog_amount(self.push_values(), distance)
    }
}

/// The fraction of a colour the built-in `chunk.frag` replaces by the fog colour, computed
/// the same way from the pushed values, to pin down what the values mean. The shader's
/// expression is pinned to this copy by a test in `shader/mod.rs`.
fn fog_amount(values: [f32; 4], distance: f32) -> f32 {
    let t = ((distance - values[0]) * values[2]).clamp(0.0, 1.0);
    let edge = t * t * (3.0 - 2.0 * t);
    let haze = 1.0 - (-distance * distance * values[3]).exp2();
    1.0 - (1.0 - haze) * (1.0 - edge)
}

#[cfg(test)]
mod tests {
    use glam::{Mat4, Vec3, Vec4};

    use super::*;
    use crate::frustum::Frustum;
    use crate::tile_box::{FULL_HEIGHT, tile_box};
    use vox_world::{ChunkPos, TilePos};

    /// An edge fade from 100 to 300 blocks without haze.
    const EDGE_ONLY: Fog = Fog {
        start: 100.0,
        end: 300.0,
        ..Fog::OFF
    };

    /// Distance of the far plane of the test cameras, in blocks.
    const FAR: f32 = 500.0;

    /// The projection of the test cameras: 90 degrees field of view, square window, near
    /// 0.1, far [`FAR`], as the game builds it (glam, Vulkan clip space).
    fn projection() -> Mat4 {
        glam::camera::rh::proj::vulkan::perspective(std::f32::consts::FRAC_PI_2, 1.0, 0.1, FAR)
    }

    /// A camera at `eye` looking along -Z, with its matrix built around the origin as
    /// [`CameraView::view_projection`] asks.
    fn camera_at(eye: Vec3) -> CameraView {
        let view = glam::camera::rh::view::look_at_mat4(Vec3::ZERO, Vec3::NEG_Z, Vec3::Y);
        CameraView {
            view_projection: (projection() * view).to_cols_array_2d(),
            position: eye.to_array(),
        }
    }

    /// The distance at which the far plane of a column-major Vulkan projection lies along
    /// the view axis: where clip `z` reaches clip `w`.
    fn far_plane_distance(matrix: Mat4) -> f32 {
        // Along the view axis (-Z), z_clip = a * d + b and w_clip = c * d + e at distance d.
        let row = |i: usize| matrix.row(i);
        let along = |r: Vec4| (-r.z, r.w);
        let (a, b) = along(row(2));
        let (c, e) = along(row(3));
        (e - b) / (a - c)
    }

    #[test]
    fn a_full_f32_matrix_loses_the_far_plane_a_million_blocks_out() {
        // Why the caller passes the matrix without translation: removing the translation
        // from a full matrix afterwards, even in f64, cannot bring back what f32 rounded.
        let eye = Vec3::new(1_048_576.0, 60.0, -1_048_576.0);
        let full =
            projection() * glam::camera::rh::view::look_at_mat4(eye, eye + Vec3::NEG_Z, Vec3::Y);
        let m = full.to_cols_array_2d();
        let mut removed = m;
        for (row, value) in removed[3].iter_mut().enumerate() {
            let sum: f64 = (0..3)
                .map(|column| f64::from(m[column][row]) * f64::from(eye[column]))
                .sum();
            *value = (sum + f64::from(m[3][row])) as f32;
        }
        let lost = far_plane_distance(Mat4::from_cols_array_2d(&removed));
        // 625 is what this glam version and this position give; the point is "far off".
        assert!((lost - 625.0).abs() < 1.0, "far plane at {lost}");
        let kept = far_plane_distance(Mat4::from_cols_array_2d(&camera_at(eye).view_projection));
        assert!((kept - FAR).abs() < 1.0, "far plane at {kept}");
    }

    #[test]
    fn relative_origins_are_exact_far_from_the_world_origin() {
        let camera = CameraView {
            position: [1_000_000.5, 60.25, -2_000_000.0],
            ..CameraView::IDENTITY
        };
        assert_eq!(
            camera.relative([1_000_032, 64, -2_000_032]),
            [31.5, 3.75, -32.0]
        );
    }

    #[test]
    fn the_relative_frustum_culls_relative_boxes_far_from_the_origin() {
        let eye = Vec3::new(1_048_576.0, 60.0, -1_048_576.0);
        let camera = camera_at(eye);
        let frustum = Frustum::from_view_projection(&camera.view_projection);
        let sees = |origin: [i32; 3]| {
            let tile = TilePos::chunk(ChunkPos::ORIGIN);
            let (min, max) = tile_box(camera.relative(origin), tile, FULL_HEIGHT);
            frustum.may_see_box(min, max)
        };
        let [x, y, z] = eye.to_array().map(|value| value as i32);
        assert!(sees([x - 16, y - 16, z - 64]), "ahead");
        assert!(!sees([x - 16, y - 16, z + 64]), "behind");
        assert!(!sees([x - 16, y - 16, z - 600]), "beyond the far plane");
        assert!(!sees([x + 200, y - 16, z - 64]), "to the right");
    }

    #[test]
    fn fog_values_are_start_end_the_inverse_span_and_the_haze() {
        assert_eq!(EDGE_ONLY.push_values(), [100.0, 300.0, 0.005, 0.0]);
        let hazy = Fog {
            haze_half_distance: 1000.0,
            ..EDGE_ONLY
        };
        assert_eq!(hazy.push_values(), [100.0, 300.0, 0.005, 1.0e-6]);
        // Haze alone, without an edge fade.
        let haze_only = Fog {
            haze_half_distance: 1000.0,
            ..Fog::OFF
        };
        assert_eq!(haze_only.push_values(), [0.0, 0.0, 0.0, 1.0e-6]);
        assert!((fog_amount(haze_only.push_values(), 1000.0) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn haze_is_half_at_its_distance_and_combines_with_the_edge() {
        let values = Fog {
            start: 1000.0,
            end: 2000.0,
            haze_half_distance: 4000.0,
            ..Fog::OFF
        }
        .push_values();
        assert_eq!(fog_amount(values, 0.0), 0.0);
        // Before the edge fade: haze alone, 1 - 2^(-1/16) at a quarter of its distance.
        assert!((fog_amount(values, 1000.0) - 0.042_41).abs() < 1e-4);
        // In the middle of the edge fade: 1 - (1 - haze) * (1 - 0.5).
        let haze = 1.0 - (-(1500.0_f32 / 4000.0).powi(2)).exp2();
        assert!((fog_amount(values, 1500.0) - (1.0 - (1.0 - haze) * 0.5)).abs() < 1e-6);
        assert_eq!(fog_amount(values, 2000.0), 1.0);
    }

    #[test]
    fn fog_is_none_before_start_full_from_end_and_smooth_between() {
        let values = EDGE_ONLY.push_values();
        assert_eq!(fog_amount(values, 0.0), 0.0);
        assert_eq!(fog_amount(values, 100.0), 0.0);
        assert_eq!(fog_amount(values, 200.0), 0.5);
        assert_eq!(fog_amount(values, 300.0), 1.0);
        assert_eq!(fog_amount(values, 10_000.0), 1.0);
        // Smoothstep: flat at both ends, so the first tenth adds less than a tenth.
        assert!(fog_amount(values, 120.0) < 0.1);
    }

    #[test]
    fn fog_that_is_off_pushes_zeros_and_fogs_nothing() {
        let broken = [
            Fog::OFF,
            Fog {
                start: 300.0,
                end: 100.0,
                ..Fog::OFF
            },
            Fog {
                start: f32::NAN,
                end: 100.0,
                ..Fog::OFF
            },
            Fog {
                start: f32::NEG_INFINITY,
                end: 100.0,
                ..Fog::OFF
            },
            Fog {
                start: 0.0,
                end: f32::INFINITY,
                ..Fog::OFF
            },
            Fog {
                start: -f32::MAX,
                end: f32::MAX,
                ..Fog::OFF
            },
            Fog {
                start: 0.0,
                end: f32::MIN_POSITIVE / 8.0,
                ..Fog::OFF
            },
        ];
        for fog in broken {
            assert!(!fog.is_enabled(), "{fog:?}");
            assert_eq!(fog.push_values(), [0.0; 4], "{fog:?}");
            assert_eq!(fog_amount(fog.push_values(), 1.0e9), 0.0, "{fog:?}");
        }
    }

    #[test]
    fn the_fog_colour_is_pushed_and_cleared_opaque() {
        let fog = Fog {
            color: [0.1, 0.2, 0.3],
            ..EDGE_ONLY
        };
        assert_eq!(fog.color_values(), [0.1, 0.2, 0.3, 1.0]);
        let [r, g, b] = Fog::SKY_COLOR;
        assert_eq!(Fog::OFF.color_values(), [r, g, b, 1.0]);
    }

    #[test]
    fn haze_that_is_not_a_positive_finite_distance_is_off() {
        let distances = [
            0.0,
            -5.0,
            f32::NAN,
            f32::INFINITY,
            f32::MAX,
            f32::MIN_POSITIVE,
        ];
        for haze_half_distance in distances {
            let fog = Fog {
                haze_half_distance,
                ..EDGE_ONLY
            };
            assert_eq!(fog.push_values()[3], 0.0, "{fog:?}");
        }
    }
}
