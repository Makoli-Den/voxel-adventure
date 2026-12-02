//! Numbers the reference shader pack (`packs/reference/`) repeats between files that cannot
//! share them: GLSL has no `#include`, and `pack.json` cannot read a shader. These tests keep
//! the copies equal.

#![allow(clippy::unwrap_used)]

use std::fs;

/// The reference pack folder, relative to this crate's directory.
const PACK: &str = "../../packs/reference";

/// A file of the reference pack.
fn read(path: &str) -> String {
    fs::read_to_string(format!("{PACK}/{path}")).unwrap()
}

/// The value of `const <type> <name> = <value>;` in a shader.
fn shader_const(file_name: &str, name: &str) -> f64 {
    let text = read(&format!("reference/shaders/{file_name}"));
    let line = text
        .lines()
        .find(|line| line.starts_with("const ") && line.contains(&format!(" {name} = ")))
        .unwrap_or_else(|| panic!("no const {name} in {file_name}"));
    let value = line.split(" = ").nth(1).unwrap().trim_end_matches(';');
    value.parse().unwrap()
}

#[test]
fn the_beams_instance_count_is_the_grid_of_beams_vert() {
    let manifest: serde_json::Value = serde_json::from_str(&read("pack.json")).unwrap();
    let beams = manifest["effects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|effect| effect["id"] == "beams")
        .unwrap();
    let grid: f64 = ["GRID_X", "GRID_Y", "GRID_Z"]
        .iter()
        .map(|name| shader_const("beams.vert", name))
        .product();
    assert_eq!(beams["additive_instances"].as_f64(), Some(grid));
}

#[test]
fn the_ssao_blur_never_clips_a_stored_factor() {
    // ssao.frag stores 1 - STRENGTH at the darkest in an 8-bit alpha; the blur's MIN_FACTOR
    // must stay below it by more than one 8-bit step, or it would clip real factors.
    let darkest = 1.0 - shader_const("ssao.frag", "STRENGTH");
    let min_factor = shader_const("ssao_blur.frag", "MIN_FACTOR");
    let step = 1.0 / f64::from(u8::MAX);
    assert!(min_factor < darkest - step, "{min_factor} vs {darkest}");
}
