//! The player's view-distance settings: the two slider ranges, the value mapping of a slider,
//! and the small text file they are kept in, together with the length of a day and the shader
//! pack choices (`shader_pack`).
//!
//! Pure, like the other rule modules: the window code only asks for the limits, applies a new
//! value and reads or writes the file. The limits follow what the game can afford
//! ([`view_distance::effective_horizon`]: the mesh budget at the chosen radius and the depth
//! buffer of the renderer), so a slider never offers a value the game would lower again.
//!
//! The file has one `key=value` line per setting. A missing file, a missing key or a value that
//! is not a number gives the default for that setting, so a damaged file never stops the game.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::cli::{
    DEFAULT_VIEW_RADIUS, MAX_VIEW_RADIUS, MIN_HORIZON_BLOCKS, MIN_VIEW_RADIUS, Options,
};
use crate::day_cycle::{DEFAULT_DAY_MINUTES, MAX_DAY_MINUTES};
use crate::shader_pack::PackSettings;
use crate::streaming::lod::{DEFAULT_HORIZON_BLOCKS, HORIZON_STEP_BLOCKS, MAX_HORIZON_BLOCKS};
use crate::view_distance;

/// The name of the settings file, next to the executable.
pub const FILE_NAME: &str = "settings.txt";
/// The key of the full-detail radius in the file.
const VIEW_RADIUS_KEY: &str = "view_radius";
/// The key of the horizon in the file.
const HORIZON_KEY: &str = "horizon";
/// The key of the real minutes per game day in the file.
const DAY_MINUTES_KEY: &str = "day_minutes";
/// Separates a key from its value in the file.
pub(crate) const KEY_VALUE_SEPARATOR: char = '=';
/// A radius slider step, in chunks.
const VIEW_RADIUS_STEP: i32 = 1;
/// The horizon from which the horizon slider moves in [`HORIZON_COARSE_STEP_BLOCKS`]: up to
/// here a step of [`HORIZON_STEP_BLOCKS`] is a visible change, above it the haze hides most of
/// one (decision 0019).
const HORIZON_COARSE_FROM_BLOCKS: i32 = 4096;
/// The horizon slider's step above [`HORIZON_COARSE_FROM_BLOCKS`], in blocks: 32,768 in steps of
/// 256 would be 128 steps (decision 0019).
const HORIZON_COARSE_STEP_BLOCKS: i32 = 1024;

/// Where the settings file is: next to the executable, or in the working directory when the
/// executable's place is unknown.
pub fn file_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(FILE_NAME)))
        .unwrap_or_else(|| PathBuf::from(FILE_NAME))
}

/// A range of whole values with a step, the thing a slider moves over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slider {
    /// The lowest value.
    pub min: i32,
    /// The highest value; at least `min`.
    pub max: i32,
    /// The distance between two values on the slider, more than 0.
    pub step: i32,
    /// `(from, step)`: from the value `from` up, the slider moves in this larger step instead.
    pub coarse: Option<(i32, i32)>,
}

impl Slider {
    /// `value` limited to the range.
    pub fn clamp(&self, value: i32) -> i32 {
        value.clamp(self.min, self.max)
    }

    /// The values the slider stops at, lowest first: `min`, then a step at a time, and `max`
    /// (the last step may be shorter). Every stop has the same width on the track. A few dozen
    /// at most, built only when the slider is used.
    fn stops(&self) -> Vec<i32> {
        let mut stops = Vec::new();
        let mut value = self.min;
        while value < self.max {
            stops.push(value);
            let step = match self.coarse {
                Some((from, coarse)) if value >= from => coarse,
                _ => self.step,
            };
            value = value.saturating_add(step.max(1));
        }
        stops.push(self.max);
        stops
    }

    /// The index of the stop nearest to `value`, the lower one on a tie.
    fn nearest_stop(stops: &[i32], value: i32) -> usize {
        let distance = |stop: i32| (i64::from(stop) - i64::from(value)).abs();
        let mut nearest = 0;
        for (index, stop) in stops.iter().enumerate() {
            if distance(*stop) < distance(stops[nearest]) {
                nearest = index;
            }
        }
        nearest
    }

    /// The value at `fraction` of the track (0 left, 1 right; anything else is clamped): the
    /// nearest stop. The top of the range is always reachable.
    pub fn value_at(&self, fraction: f32) -> i32 {
        let stops = self.stops();
        let last = stops.len() - 1;
        let index = (fraction.clamp(0.0, 1.0) * last as f32).round() as usize;
        stops[index.min(last)]
    }

    /// Where `value` sits on the track, 0 to 1: the place of its nearest stop. A range of one
    /// value gives 0.
    pub fn fraction(&self, value: i32) -> f32 {
        let stops = self.stops();
        let last = stops.len() - 1;
        if last == 0 {
            return 0.0;
        }
        Self::nearest_stop(&stops, value) as f32 / last as f32
    }

    /// The stop `steps` stops from the one nearest to `value` (negative is lower), kept in the
    /// range.
    pub fn stepped(&self, value: i32, steps: i32) -> i32 {
        let stops = self.stops();
        let last = stops.len() - 1;
        let from = Self::nearest_stop(&stops, value) as i64;
        let to = (from + i64::from(steps)).clamp(0, last as i64) as usize;
        stops[to]
    }
}

/// What the player can set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Radius in chunks of the full-detail circle around the camera.
    pub view_radius: i32,
    /// How far the terrain reaches with coarser tiles, in blocks (0: no tiles).
    pub horizon: i32,
    /// Real minutes per game day, 0 to [`MAX_DAY_MINUTES`]; 0 keeps it noon. Only in the file.
    pub day_minutes: i32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            view_radius: DEFAULT_VIEW_RADIUS,
            horizon: DEFAULT_HORIZON_BLOCKS,
            day_minutes: DEFAULT_DAY_MINUTES,
        }
    }
}

impl Settings {
    /// The radius slider: it does not depend on the other setting.
    pub fn radius_slider() -> Slider {
        Slider {
            min: MIN_VIEW_RADIUS,
            max: MAX_VIEW_RADIUS,
            step: VIEW_RADIUS_STEP,
            coarse: None,
        }
    }

    /// The horizon slider at `view_radius`: its top is the farthest horizon the game keeps at
    /// that radius, given the renderer's `depth_limit` (`DepthMode::max_horizon`). Steps are
    /// the budget's own step, [`HORIZON_STEP_BLOCKS`], up to [`HORIZON_COARSE_FROM_BLOCKS`] and
    /// [`HORIZON_COARSE_STEP_BLOCKS`] above.
    pub fn horizon_slider(view_radius: i32, depth_limit: Option<u32>) -> Slider {
        let top = view_distance::effective_horizon(MAX_HORIZON_BLOCKS, view_radius, depth_limit);
        Slider {
            min: MIN_HORIZON_BLOCKS,
            max: top.blocks.max(MIN_HORIZON_BLOCKS),
            step: HORIZON_STEP_BLOCKS,
            coarse: Some((HORIZON_COARSE_FROM_BLOCKS, HORIZON_COARSE_STEP_BLOCKS)),
        }
    }

    /// These settings with the radius set, kept in range. The wanted horizon is kept as it is;
    /// [`Self::shown_horizon`] is what the game uses at the new radius.
    pub fn with_radius(self, view_radius: i32) -> Self {
        Self {
            view_radius: Self::radius_slider().clamp(view_radius),
            ..self
        }
    }

    /// These settings with the horizon set, kept in the range the radius allows.
    pub fn with_horizon(self, horizon: i32, depth_limit: Option<u32>) -> Self {
        let slider = Self::horizon_slider(self.view_radius, depth_limit);
        Self {
            horizon: slider.clamp(horizon),
            ..self
        }
    }

    /// The horizon the game uses: the wanted one, lowered to what the radius and the renderer
    /// allow. The wanted horizon stays in the settings, so a smaller radius brings it back.
    pub fn shown_horizon(self, depth_limit: Option<u32>) -> i32 {
        view_distance::effective_horizon(self.horizon, self.view_radius, depth_limit).blocks
    }

    /// These settings with every value the command line gave put over the file's: the command
    /// line wins.
    pub fn with_overrides(self, options: &Options) -> Self {
        Self {
            view_radius: if options.view_radius_given {
                options.view_radius
            } else {
                self.view_radius
            },
            horizon: if options.horizon_given {
                options.horizon
            } else {
                self.horizon
            },
            ..self
        }
    }

    /// Reads settings from file text; a line that is not understood keeps the default of its
    /// setting. Values are limited to the ranges the command line accepts.
    pub fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once(KEY_VALUE_SEPARATOR) else {
                continue;
            };
            let Ok(value) = value.trim().parse::<i32>() else {
                continue;
            };
            match key.trim() {
                VIEW_RADIUS_KEY => settings.view_radius = Self::radius_slider().clamp(value),
                HORIZON_KEY => {
                    settings.horizon = value.clamp(MIN_HORIZON_BLOCKS, MAX_HORIZON_BLOCKS)
                }
                DAY_MINUTES_KEY => settings.day_minutes = value.clamp(0, MAX_DAY_MINUTES),
                _ => {}
            }
        }
        settings
    }

    /// The file text of these settings.
    pub fn to_text(self) -> String {
        let sep = KEY_VALUE_SEPARATOR;
        format!(
            "{VIEW_RADIUS_KEY}{sep}{}\n{HORIZON_KEY}{sep}{}\n{DAY_MINUTES_KEY}{sep}{}\n",
            self.view_radius, self.horizon, self.day_minutes
        )
    }

    /// The settings in the file at `path`; the defaults when it is missing or unreadable (the
    /// first run has no file).
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path).map_or_else(|_| Self::default(), |text| Self::parse(&text))
    }

    /// Writes the settings and the shader pack choices `pack` to `path`.
    ///
    /// # Errors
    /// The error of writing the file.
    pub fn save(self, pack: &PackSettings, path: &Path) -> io::Result<()> {
        fs::write(path, self.to_text() + &pack.to_text())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vox_render::D24_MAX_HORIZON;

    const SLIDER: Slider = Slider {
        min: 0,
        max: 1000,
        step: 250,
        coarse: None,
    };

    #[test]
    fn value_at_snaps_to_steps_and_reaches_both_ends() {
        assert_eq!(SLIDER.value_at(0.0), 0);
        assert_eq!(SLIDER.value_at(1.0), 1000);
        assert_eq!(SLIDER.value_at(0.30), 250);
        assert_eq!(SLIDER.value_at(0.40), 500);
        assert_eq!(SLIDER.value_at(-3.0), 0);
        assert_eq!(SLIDER.value_at(7.0), 1000);
    }

    #[test]
    fn the_top_is_reachable_when_it_is_not_a_whole_step() {
        let slider = Slider {
            min: 0,
            max: 1000,
            step: 300,
            coarse: None,
        };
        assert_eq!(slider.value_at(1.0), 1000);
    }

    #[test]
    fn fraction_inverts_value_at() {
        for value in [0, 250, 500, 750, 1000] {
            assert_eq!(SLIDER.value_at(SLIDER.fraction(value)), value);
        }
        assert_eq!(SLIDER.fraction(5000), 1.0);
        let single = Slider {
            min: 3,
            max: 3,
            step: 1,
            coarse: None,
        };
        assert_eq!(single.fraction(3), 0.0);
    }

    #[test]
    fn stepped_moves_by_steps_and_stops_at_the_ends() {
        assert_eq!(SLIDER.stepped(500, 1), 750);
        assert_eq!(SLIDER.stepped(500, -2), 0);
        assert_eq!(SLIDER.stepped(0, -1), 0);
        assert_eq!(SLIDER.stepped(1000, 1), 1000);
        assert_eq!(SLIDER.stepped(i32::MAX, 1), 1000);
    }

    #[test]
    fn a_coarse_step_takes_over_from_its_value_and_every_stop_is_as_wide() {
        let slider = Slider {
            min: 0,
            max: 5000,
            step: 1000,
            coarse: Some((2000, 2500)),
        };
        assert_eq!(slider.stops(), vec![0, 1000, 2000, 4500, 5000]);
        assert_eq!(slider.value_at(0.5), 2000);
        assert_eq!(slider.value_at(0.75), 4500);
        assert_eq!(slider.fraction(4500), 0.75);
        assert_eq!(slider.stepped(1000, 2), 4500);
        assert_eq!(slider.stepped(4400, -1), 2000);
        assert_eq!(slider.stepped(5000, 3), 5000);
    }

    #[test]
    fn the_horizon_slider_has_fine_steps_to_4096_and_coarse_ones_above() {
        let stops = Settings::horizon_slider(DEFAULT_VIEW_RADIUS, None).stops();
        for pair in stops.windows(2) {
            let step = pair[1] - pair[0];
            let most = if pair[0] < HORIZON_COARSE_FROM_BLOCKS {
                HORIZON_STEP_BLOCKS
            } else {
                HORIZON_COARSE_STEP_BLOCKS
            };
            assert!((1..=most).contains(&step), "{pair:?}");
        }
        assert!(stops.contains(&HORIZON_COARSE_FROM_BLOCKS));
        assert!(stops.contains(&DEFAULT_HORIZON_BLOCKS));
    }

    #[test]
    fn the_horizon_slider_top_follows_radius_and_depth_buffer() {
        let free = Settings::horizon_slider(DEFAULT_VIEW_RADIUS, None);
        assert_eq!(free.max, MAX_HORIZON_BLOCKS.min(free.max));
        assert!(free.max > 0);
        let d24 = Settings::horizon_slider(DEFAULT_VIEW_RADIUS, Some(D24_MAX_HORIZON));
        assert_eq!(d24.max, D24_MAX_HORIZON as i32);
        let wide = Settings::horizon_slider(MAX_VIEW_RADIUS, None);
        assert!(wide.max <= free.max);
    }

    #[test]
    fn a_radius_change_keeps_the_wanted_horizon() {
        let settings = Settings {
            view_radius: DEFAULT_VIEW_RADIUS,
            horizon: MAX_HORIZON_BLOCKS,
            ..Settings::default()
        };
        let wide = settings.with_radius(MAX_VIEW_RADIUS);
        assert_eq!(wide.view_radius, MAX_VIEW_RADIUS);
        assert_eq!(wide.horizon, settings.horizon, "the wanted horizon is kept");
        // The mesh budget keeps the whole horizon at every radius the game allows.
        let shown = wide.shown_horizon(None);
        assert_eq!(shown, Settings::horizon_slider(MAX_VIEW_RADIUS, None).max);
        assert_eq!(shown, settings.horizon);
        let back = wide.with_radius(DEFAULT_VIEW_RADIUS);
        assert_eq!(back.shown_horizon(None), settings.shown_horizon(None));
        assert_eq!(settings.with_radius(1000).view_radius, MAX_VIEW_RADIUS);
    }

    #[test]
    fn the_depth_buffer_caps_the_horizon() {
        let capped = Settings::default().with_horizon(MAX_HORIZON_BLOCKS, Some(D24_MAX_HORIZON));
        assert_eq!(capped.horizon, D24_MAX_HORIZON as i32);
        assert_eq!(Settings::default().with_horizon(-5, None).horizon, 0);
    }

    #[test]
    fn text_round_trips() {
        let settings = Settings {
            view_radius: 5,
            horizon: 1792,
            day_minutes: 0,
        };
        assert_eq!(Settings::parse(&settings.to_text()), settings);
    }

    #[test]
    fn parse_keeps_defaults_for_bad_lines_and_clamps_numbers() {
        let text = "junk\nview_radius = 99\nhorizon=abc\nunknown=4\n";
        let parsed = Settings::parse(text);
        assert_eq!(parsed.view_radius, MAX_VIEW_RADIUS);
        assert_eq!(parsed.horizon, DEFAULT_HORIZON_BLOCKS);
        assert_eq!(Settings::parse("day_minutes=-3").day_minutes, 0);
        assert_eq!(
            Settings::parse("day_minutes=99999").day_minutes,
            MAX_DAY_MINUTES
        );
        assert_eq!(
            Settings::parse("horizon=999999").horizon,
            MAX_HORIZON_BLOCKS
        );
        assert_eq!(Settings::parse(""), Settings::default());
    }

    #[test]
    fn the_command_line_wins_over_the_file() {
        let file = Settings {
            view_radius: 5,
            horizon: 512,
            day_minutes: 7,
        };
        let none = Options::default();
        assert_eq!(file.with_overrides(&none), file);
        let radius = Options {
            view_radius: 12,
            view_radius_given: true,
            ..Options::default()
        };
        assert_eq!(
            file.with_overrides(&radius),
            Settings {
                view_radius: 12,
                ..file
            }
        );
        let horizon = Options {
            horizon: 0,
            horizon_given: true,
            ..Options::default()
        };
        assert_eq!(
            file.with_overrides(&horizon),
            Settings { horizon: 0, ..file }
        );
    }

    #[test]
    fn save_then_load_returns_the_same_settings_and_a_missing_file_gives_defaults() {
        let dir = std::env::temp_dir().join(format!("vox-settings-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE_NAME);
        assert_eq!(Settings::load(&path), Settings::default());
        let settings = Settings {
            view_radius: 3,
            horizon: 256,
            day_minutes: 5,
        };
        let pack = PackSettings {
            shader_pack: Some("test".to_owned()),
            ..PackSettings::default()
        };
        settings.save(&pack, &path).unwrap();
        assert_eq!(Settings::load(&path), settings);
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(PackSettings::parse(&text), pack);
        fs::remove_dir_all(&dir).unwrap();
    }
}
