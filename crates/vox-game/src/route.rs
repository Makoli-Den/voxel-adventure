//! The benchmark route of `--route`: a fixed flight from the start pose and a figure line per
//! second on stdout, so runs of the same build and settings can be compared (roadmap phase 0).
//!
//! The pose is a pure function of the time since the first frame, not of the frame count, so a
//! faster build covers the same path in the same time and the world seed fixes the terrain.
//! Streaming still depends on timing, so two runs are close, not identical.

use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use glam::Vec3;
use vox_render::RenderStats;

use crate::camera::Camera;
use crate::cli::FLY_SPEED;
use crate::metrics::millis;

/// Seconds standing at the start pose first: the first fill finishes (well under a second at
/// the largest settings, see `docs/benchmarks.md`) and the standing scene is measured.
const HOLD_SECONDS: f32 = 5.0;
/// Seconds of level flight along the start heading at [`FLY_SPEED`] after the hold: 3,200
/// blocks, which crosses tile level borders, so streaming and mesh replacement are measured.
const FLY_SECONDS: f32 = 20.0;
/// Seconds of one full turn on the spot at the end of the flight, so every direction is drawn.
const TURN_SECONDS: f32 = 10.0;
/// The length of the route; the game quits after it.
pub const ROUTE_SECONDS: f32 = HOLD_SECONDS + FLY_SECONDS + TURN_SECONDS;

/// Where the route is `t` seconds after its start: the blocks flown along the start heading and
/// the yaw turned since the start, in radians (positive turns right, as `Camera::look`). Times
/// past the end keep the end pose.
fn pose(t: f32) -> (f32, f32) {
    let flown = (t - HOLD_SECONDS).clamp(0.0, FLY_SECONDS) * FLY_SPEED;
    let turning = (t - HOLD_SECONDS - FLY_SECONDS).clamp(0.0, TURN_SECONDS);
    (flown, turning / TURN_SECONDS * TAU)
}

/// The level unit vector a camera with `yaw` looks along (yaw 0 looks along -Z, as `Camera`).
fn heading(yaw: f32) -> Vec3 {
    let (sin_yaw, cos_yaw) = yaw.sin_cos();
    Vec3::new(sin_yaw, 0.0, -cos_yaw)
}

/// Sums of the frames of one route second.
#[derive(Clone, Copy, Debug, Default)]
struct Tally {
    frames: u32,
    /// Sum of the frame intervals, in seconds.
    interval: f64,
    /// The longest frame interval: spikes hide in the averages.
    worst: Duration,
    /// Sum of the work times (CPU, GPU wait included, see `metrics`), in seconds.
    work: f64,
    /// Sum of the renderer's CPU recording times (`RenderStats::cpu_record_time`), in seconds.
    record: f64,
    /// Frames that had GPU times.
    gpu_frames: u32,
    /// Sums of the whole-frame GPU time and of each pass in frame order (shadow, chunks,
    /// water, sky, additive, post, overlay), in milliseconds.
    gpu: [f64; 8],
    /// The draw counts of the second's last frame.
    meshes: usize,
    triangles: u64,
}

impl Tally {
    fn add(&mut self, interval: Duration, work: Duration, stats: &RenderStats) {
        self.frames += 1;
        self.interval += interval.as_secs_f64();
        self.worst = self.worst.max(interval);
        self.work += work.as_secs_f64();
        self.record += stats.cpu_record_time.as_secs_f64();
        let times = [
            stats.gpu_time,
            stats.gpu_shadow_time,
            stats.gpu_chunk_time,
            stats.gpu_water_time,
            stats.gpu_sky_time,
            stats.gpu_additive_time,
            stats.gpu_post_time,
            stats.gpu_overlay_time,
        ];
        // The renderer fills all of them from one frame or none.
        if times.iter().all(Option::is_some) {
            self.gpu_frames += 1;
            for (sum, time) in self.gpu.iter_mut().zip(times.into_iter().flatten()) {
                *sum += millis(time);
            }
        }
        self.meshes = stats.meshes_drawn;
        self.triangles = stats.triangles;
    }

    /// The figure line of route second `second`; `None` for a second without frames.
    fn line(&self, second: u64) -> Option<String> {
        if self.frames == 0 || self.interval <= 0.0 {
            return None;
        }
        let frames = f64::from(self.frames);
        let gpu = if self.gpu_frames == 0 {
            "gpu n/a".to_owned()
        } else {
            let [total, shadow, chunks, water, sky, additive, post, overlay] =
                self.gpu.map(|sum| sum / f64::from(self.gpu_frames));
            format!(
                "gpu {total:.2} ms (shadow {shadow:.2}, chunks {chunks:.2}, water {water:.2}, sky {sky:.2}, additive {additive:.2}, post {post:.2}, overlay {overlay:.2})"
            )
        };
        Some(format!(
            "Route {second:>2} s: {:.0} fps | frame {:.2} ms (worst {:.2}) | work {:.2} ms | record {:.3} ms | {gpu} | {} meshes, {} triangles",
            frames / self.interval,
            millis(Duration::from_secs_f64(self.interval / frames)),
            millis(self.worst),
            millis(Duration::from_secs_f64(self.work / frames)),
            millis(Duration::from_secs_f64(self.record / frames)),
            self.meshes,
            self.triangles,
        ))
    }
}

/// The running route: where the camera is and the figures of the current second.
#[derive(Debug)]
pub struct Route {
    start: Vec3,
    yaw: f32,
    pitch: f32,
    /// When the first frame asked for the camera; `None` before.
    started: Option<Instant>,
    /// Route time of the current frame.
    now: f32,
    /// The whole route second the tally belongs to.
    second: u64,
    tally: Tally,
}

impl Route {
    /// A route that starts at `start` looking along `yaw` and `pitch` (as `Camera::new`).
    pub fn new(start: Vec3, yaw: f32, pitch: f32) -> Self {
        Self {
            start,
            yaw,
            pitch,
            started: None,
            now: 0.0,
            second: 0,
            tally: Tally::default(),
        }
    }

    /// The camera of the current frame. The first call starts the route clock.
    pub fn camera(&mut self) -> Camera {
        let started = *self.started.get_or_insert_with(Instant::now);
        self.now = started.elapsed().as_secs_f32();
        let (flown, turned) = pose(self.now);
        let position = self.start + heading(self.yaw) * flown;
        Camera::new(position, self.yaw + turned, self.pitch)
    }

    /// Whether the route is over: the game should quit.
    pub fn finished(&self) -> bool {
        self.now >= ROUTE_SECONDS
    }

    /// Adds the current frame, which came `interval` after the previous one and took `work`
    /// to produce; returns the line of the previous second when this frame is the
    /// first of a new one.
    pub fn record(
        &mut self,
        interval: Duration,
        work: Duration,
        stats: &RenderStats,
    ) -> Option<String> {
        // Lossless enough: the route lasts seconds, far below the f32 integer limit.
        let second = self.now as u64;
        let mut line = None;
        if second != self.second {
            line = self.tally.line(self.second);
            self.tally = Tally::default();
            self.second = second;
        }
        self.tally.add(interval, work, stats);
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_route_holds_then_flies_then_turns() {
        assert_eq!(pose(0.0), (0.0, 0.0));
        assert_eq!(pose(HOLD_SECONDS), (0.0, 0.0));
        let (flown, turned) = pose(HOLD_SECONDS + FLY_SECONDS);
        assert_eq!(flown, FLY_SPEED * FLY_SECONDS);
        assert_eq!(turned, 0.0);
        let (end, full_turn) = pose(ROUTE_SECONDS);
        assert_eq!(end, flown);
        assert!((full_turn - TAU).abs() < 1e-6);
        assert_eq!(pose(ROUTE_SECONDS * 2.0), pose(ROUTE_SECONDS));
    }

    #[test]
    fn the_flight_follows_the_start_heading_like_the_camera() {
        for yaw in [0.0, 1.0, 4.0] {
            let camera = Camera::new(Vec3::ZERO, yaw, 0.0);
            assert!((heading(yaw) - camera.forward()).length() < 1e-6);
        }
    }

    #[test]
    fn a_line_is_printed_when_a_second_is_complete() {
        let mut route = Route::new(Vec3::ZERO, 0.0, 0.0);
        let stats = RenderStats {
            meshes_drawn: 7,
            triangles: 900,
            gpu_time: Some(Duration::from_millis(3)),
            gpu_shadow_time: Some(Duration::from_micros(100)),
            gpu_chunk_time: Some(Duration::from_micros(1_400)),
            gpu_water_time: Some(Duration::from_micros(500)),
            gpu_sky_time: Some(Duration::from_micros(200)),
            gpu_additive_time: Some(Duration::from_micros(300)),
            gpu_post_time: Some(Duration::from_micros(400)),
            gpu_overlay_time: Some(Duration::from_micros(100)),
            cpu_record_time: Duration::from_micros(250),
            ..RenderStats::default()
        };
        let frame = Duration::from_millis(10);
        for step in 0..100 {
            route.now = step as f32 * 0.01;
            assert_eq!(route.record(frame, frame / 2, &stats), None);
        }
        route.now = 1.0;
        let line = route.record(frame, frame / 2, &stats).unwrap();
        assert_eq!(
            line,
            "Route  0 s: 100 fps | frame 10.00 ms (worst 10.00) | work 5.00 ms | record 0.250 ms | gpu 3.00 ms (shadow 0.10, chunks 1.40, water 0.50, sky 0.20, additive 0.30, post 0.40, overlay 0.10) | 7 meshes, 900 triangles"
        );
        assert!(line.is_ascii());
    }

    #[test]
    fn a_second_without_gpu_times_says_so() {
        let mut tally = Tally::default();
        tally.add(
            Duration::from_millis(5),
            Duration::ZERO,
            &RenderStats::default(),
        );
        assert!(tally.line(3).unwrap().contains("gpu n/a"));
        assert_eq!(Tally::default().line(0), None);
    }

    #[test]
    fn the_route_ends_after_its_length() {
        let mut route = Route::new(Vec3::ZERO, 0.0, 0.0);
        assert!(!route.finished());
        route.now = ROUTE_SECONDS;
        assert!(route.finished());
    }
}
