//! The player's view-distance settings: the two slider ranges, the value mapping of a slider,
//! and the small text file they are kept in.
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
use crate::streaming::lod::{DEFAULT_HORIZON_BLOCKS, HORIZON_STEP_BLOCKS, MAX_HORIZON_BLOCKS};
use crate::view_distance;

/// The name of the settings file, next to the executable.
pub const FILE_NAME: &str = "settings.txt";
/// The key of the full-detail radius in the file.
const VIEW_RADIUS_KEY: &str = "view_radius";
/// The key of the horizon in the file.
const HORIZON_KEY: &str = "horizon";
/// Separates a key from its value in the file.
const KEY_VALUE_SEPARATOR: char = '=';
/// A radius slider step, in chunks.
const VIEW_RADIUS_STEP: i32 = 1;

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
}

impl Slider {
    /// `value` limited to the range.
    pub fn clamp(&self, value: i32) -> i32 {
        value.clamp(self.min, self.max)
    }

    /// The value at `fraction` of the track (0 left, 1 right; anything else is clamped), on the
    /// nearest step. The top of the range is always reachable, also when it is not a whole
    /// number of steps from `min`.
    pub fn value_at(&self, fraction: f32) -> i32 {
        let along = fraction.clamp(0.0, 1.0) * (self.max - self.min) as f32;
        let steps = (along / self.step as f32).round() as i32;
        let stepped = self.clamp(self.min + steps * self.step);
        // The last step may be shorter than the others: the top competes with the grid.
        let to_value = |value: i32| ((value - self.min) as f32 - along).abs();
        if to_value(self.max) < to_value(stepped) {
            self.max
        } else {
            stepped
        }
    }

    /// Where `value` sits on the track, 0 to 1. A range of one value gives 0.
    pub fn fraction(&self, value: i32) -> f32 {
        if self.max == self.min {
            return 0.0;
        }
        (self.clamp(value) - self.min) as f32 / (self.max - self.min) as f32
    }

    /// The value `steps` steps from `value` (negative is lower), kept in the range.
    pub fn stepped(&self, value: i32, steps: i32) -> i32 {
        self.clamp(value.saturating_add(steps.saturating_mul(self.step)))
    }
}

/// What the player can set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Radius in chunks of the full-detail circle around the camera.
    pub view_radius: i32,
    /// How far the terrain reaches with coarser tiles, in blocks (0: no tiles).
    pub horizon: i32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            view_radius: DEFAULT_VIEW_RADIUS,
            horizon: DEFAULT_HORIZON_BLOCKS,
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
        }
    }

    /// The horizon slider at `view_radius`: its top is the farthest horizon the game keeps at
    /// that radius, given the renderer's `depth_limit` (`DepthMode::max_horizon`). Steps are
    /// the budget's own step, [`HORIZON_STEP_BLOCKS`].
    pub fn horizon_slider(view_radius: i32, depth_limit: Option<u32>) -> Slider {
        let top = view_distance::effective_horizon(MAX_HORIZON_BLOCKS, view_radius, depth_limit);
        Slider {
            min: MIN_HORIZON_BLOCKS,
            max: top.blocks.max(MIN_HORIZON_BLOCKS),
            step: HORIZON_STEP_BLOCKS,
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
                _ => {}
            }
        }
        settings
    }

    /// The file text of these settings.
    pub fn to_text(self) -> String {
        format!(
            "{VIEW_RADIUS_KEY}{KEY_VALUE_SEPARATOR}{}\n{HORIZON_KEY}{KEY_VALUE_SEPARATOR}{}\n",
            self.view_radius, self.horizon
        )
    }

    /// The settings in the file at `path`; the defaults when it is missing or unreadable (the
    /// first run has no file).
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path).map_or_else(|_| Self::default(), |text| Self::parse(&text))
    }

    /// Writes the settings to `path`.
    ///
    /// # Errors
    /// The error of writing the file.
    pub fn save(self, path: &Path) -> io::Result<()> {
        fs::write(path, self.to_text())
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
    fn a_larger_radius_lowers_the_shown_horizon_but_keeps_the_wanted_one() {
        let settings = Settings {
            view_radius: DEFAULT_VIEW_RADIUS,
            horizon: MAX_HORIZON_BLOCKS,
        };
        let wide = settings.with_radius(MAX_VIEW_RADIUS);
        assert_eq!(wide.view_radius, MAX_VIEW_RADIUS);
        assert_eq!(wide.horizon, settings.horizon, "the wanted horizon is kept");
        let shown = wide.shown_horizon(None);
        assert_eq!(shown, Settings::horizon_slider(MAX_VIEW_RADIUS, None).max);
        assert!(shown < settings.horizon);
        // A smaller radius brings the wanted horizon back.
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
        };
        assert_eq!(Settings::parse(&settings.to_text()), settings);
    }

    #[test]
    fn parse_keeps_defaults_for_bad_lines_and_clamps_numbers() {
        let text = "junk\nview_radius = 99\nhorizon=abc\nunknown=4\n";
        let parsed = Settings::parse(text);
        assert_eq!(parsed.view_radius, MAX_VIEW_RADIUS);
        assert_eq!(parsed.horizon, DEFAULT_HORIZON_BLOCKS);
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
                horizon: 512
            }
        );
        let horizon = Options {
            horizon: 0,
            horizon_given: true,
            ..Options::default()
        };
        assert_eq!(
            file.with_overrides(&horizon),
            Settings {
                view_radius: 5,
                horizon: 0
            }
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
        };
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path), settings);
        fs::remove_dir_all(&dir).unwrap();
    }
}
