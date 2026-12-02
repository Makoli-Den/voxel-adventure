//! The time of day and where the sun stands (decision 0021): world state the game keeps and
//! hands to the renderer every frame. The built-in shaders ignore it; shader packs light the
//! world with it, and mobs will read it later.
//!
//! A day is a full turn of the sun: it rises in the east (+X) at a quarter of the day, stands
//! highest at noon (half the day) and sets in the west (-X) at three quarters.

use std::f32::consts::TAU;

use vox_render::Sun;

/// Real minutes per game day when the settings do not say: slow enough that the light does not
/// visibly move while the player looks, fast enough to see a sunset in a session.
pub const DEFAULT_DAY_MINUTES: i32 = 20;
/// The longest day the settings accept, in real minutes: a real day.
pub const MAX_DAY_MINUTES: i32 = 24 * 60;
/// The time of day of a new world: noon, the sun's highest point (the time of day of
/// [`Sun::NOON`]).
const START_TIME_OF_DAY: f64 = 0.5;
/// The time of day of sunrise, when the sun crosses the eastern horizon.
const SUNRISE: f32 = 0.25;
/// Seconds in a minute, for the clock's double-precision arithmetic.
const SECONDS_PER_MINUTE: f64 = 60.0;
/// How far the sun's path leans from straight overhead towards +Z, in radians (about 20
/// degrees): at noon a block still casts a short shadow, which shows its shape.
const SUN_PATH_TILT: f32 = 0.35;

/// The game's clock: the time of day, advanced by the real time that passes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DayClock {
    /// From 0 to 1, 0 midnight, 0.5 noon. A double: at 1000 fps on a 1440 minute day a frame adds
    /// about 1e-8, which an f32 loses to rounding near 0.5.
    time_of_day: f64,
    /// Real minutes per day; 0 keeps the clock at noon.
    day_minutes: i32,
}

impl DayClock {
    /// A clock at noon with days of `day_minutes` real minutes (0 or less: always noon).
    pub fn new(day_minutes: i32) -> Self {
        Self {
            time_of_day: START_TIME_OF_DAY,
            day_minutes,
        }
    }

    /// Moves the clock on by `seconds` of real time, wrapping at midnight.
    pub fn advance(&mut self, seconds: f32) {
        if self.day_minutes <= 0 {
            return;
        }
        let day_seconds = f64::from(self.day_minutes) * SECONDS_PER_MINUTE;
        self.time_of_day = (self.time_of_day + f64::from(seconds) / day_seconds).rem_euclid(1.0);
    }

    /// The sun as the renderer takes it.
    pub fn sun(&self) -> Sun {
        let time_of_day = self.time_of_day as f32;
        Sun {
            direction: sun_direction(time_of_day),
            time_of_day,
        }
    }
}

/// The unit direction from the ground towards the sun at `time_of_day`: on the eastern horizon
/// (+X) at sunrise, high in the sky at noon, under the ground at night.
pub fn sun_direction(time_of_day: f32) -> [f32; 3] {
    let angle = (time_of_day - SUNRISE) * TAU;
    let (height, east) = angle.sin_cos();
    [
        east,
        height * SUN_PATH_TILT.cos(),
        height * SUN_PATH_TILT.sin(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5)
    }

    #[test]
    fn the_sun_rises_east_stands_high_at_noon_and_sets_west() {
        assert!(close(sun_direction(SUNRISE), [1.0, 0.0, 0.0]));
        let noon = sun_direction(0.5);
        assert!(noon[1] > 0.9 && noon[0].abs() < 1e-5, "{noon:?}");
        assert!(close(sun_direction(0.75), [-1.0, 0.0, 0.0]));
        assert!(sun_direction(0.0)[1] < -0.9);
    }

    #[test]
    fn the_direction_is_a_unit_vector_all_day() {
        for step in 0..=20 {
            let [x, y, z] = sun_direction(step as f32 / 20.0);
            assert!(((x * x + y * y + z * z) - 1.0).abs() < 1e-5);
        }
    }

    #[test]
    fn the_clock_starts_at_noon_and_wraps_after_a_day() {
        let mut clock = DayClock::new(DEFAULT_DAY_MINUTES);
        assert_eq!(clock.sun().time_of_day, Sun::NOON.time_of_day);
        let day = DEFAULT_DAY_MINUTES as f32 * SECONDS_PER_MINUTE as f32;
        clock.advance(day / 4.0);
        assert!((clock.sun().time_of_day - 0.75).abs() < 1e-5);
        clock.advance(day / 2.0);
        assert!((clock.sun().time_of_day - 0.25).abs() < 1e-5);
    }

    #[test]
    fn the_longest_day_still_advances_at_a_high_frame_rate() {
        let mut clock = DayClock::new(MAX_DAY_MINUTES);
        for _ in 0..1000 {
            clock.advance(0.001);
        }
        let expected = 0.5 + 1.0 / f64::from(MAX_DAY_MINUTES * 60);
        assert!(
            (clock.time_of_day - expected).abs() < 1e-9,
            "{}",
            clock.time_of_day
        );
    }

    #[test]
    fn zero_day_minutes_keep_it_noon() {
        let mut clock = DayClock::new(0);
        clock.advance(1_000.0);
        assert_eq!(clock.sun().time_of_day, Sun::NOON.time_of_day);
    }
}
