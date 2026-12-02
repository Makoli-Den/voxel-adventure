//! The on-screen metrics panel, the crosshair and the pause menu: text and shapes turned into
//! rectangles for the renderer.
//!
//! Text is drawn with an 8 by 8 pixel font (the public-domain `font8x8` table). Every row of
//! every glyph becomes one rectangle per run of lit pixels, so a letter costs a handful of
//! rectangles. The renderer draws the rectangles as colored, blended quads in window pixels,
//! and knows nothing about fonts.

use font8x8::legacy::BASIC_LEGACY;
use vox_render::{OverlayRect, RenderStats};

use crate::input_mode::{MenuButton, SettingsRow};
use crate::metrics::{LOW_0_1_PERCENT_LABEL, LOW_1_PERCENT_LABEL, Summary, millis};
use crate::selection::SLOT_KEYS;
use crate::streaming::StreamStats;

/// Separates the mod from the block in a registry name (`base:stone`).
const NAMESPACE_SEPARATOR: char = ':';
/// The first number key that selects a block; the last one is [`SLOT_KEYS`].
const FIRST_SLOT_KEY: usize = 1;

/// Pixels along each side of a font cell.
const GLYPH_PIXELS: usize = 8;
/// The character drawn for anything the font lacks.
const MISSING_GLYPH: char = '?';
/// Window pixels per font pixel.
const TEXT_SCALE: f32 = 2.0;
/// Empty font pixels between two lines of text.
const LINE_GAP_PIXELS: usize = 2;
/// Distance of the panel from the top-left corner of the window, in window pixels.
const PANEL_MARGIN: f32 = 10.0;
/// Space between the panel's edge and its text, in window pixels.
const PANEL_PADDING: f32 = 8.0;
/// The panel's background: black, mostly see-through, so the game stays visible behind it.
const PANEL_COLOR: [f32; 4] = [0.0, 0.0, 0.0, 0.55];
/// The text: opaque white.
const TEXT_COLOR: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
/// Spaces between the label column and the values.
const LABEL_GAP: usize = 1;
/// Width of the label column, so the values of all lines start at the same place: the longest
/// label (the 0.1% low, which is the longest of the labels in the panel) plus [`LABEL_GAP`].
const LABEL_WIDTH: usize = LOW_0_1_PERCENT_LABEL.len() + LABEL_GAP;

/// The font cell of `character`. Printable basic Latin has its own glyph; control characters
/// and everything outside basic Latin show as [`MISSING_GLYPH`], so a stray character is
/// visible instead of silently blank.
fn glyph(character: char) -> [u8; GLYPH_PIXELS] {
    let drawable = character.is_ascii() && !character.is_control();
    let shown = if drawable { character } else { MISSING_GLYPH };
    // `shown` is ASCII, so its code is below the 128 entries of the table.
    BASIC_LEGACY[shown as usize]
}

/// The runs of lit pixels in one glyph row as `(first pixel, length)`. In the font table the
/// lowest bit is the leftmost pixel.
fn row_runs(bits: u8) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut run_start: Option<usize> = None;
    // One step past the last pixel closes a run that reaches the edge of the cell.
    for x in 0..=GLYPH_PIXELS {
        let lit = x < GLYPH_PIXELS && (bits >> x) & 1 == 1;
        match (lit, run_start) {
            (true, None) => run_start = Some(x),
            (false, Some(start)) => {
                runs.push((start, x - start));
                run_start = None;
            }
            _ => {}
        }
    }
    runs
}

/// A rectangle in window pixels with a color.
fn rect(x: f32, y: f32, width: f32, height: f32, color: [f32; 4]) -> OverlayRect {
    OverlayRect {
        x,
        y,
        width,
        height,
        color,
    }
}

/// The rectangles of one line of text whose top-left corner is at `(x, y)` window pixels.
fn text_rects(text: &str, x: f32, y: f32) -> Vec<OverlayRect> {
    text_rects_scaled(text, x, y, TEXT_SCALE)
}

/// Like [`text_rects`], with `scale` window pixels per font pixel.
fn text_rects_scaled(text: &str, x: f32, y: f32, scale: f32) -> Vec<OverlayRect> {
    let mut rects = Vec::new();
    for (column, character) in text.chars().enumerate() {
        let cell_x = x + (column * GLYPH_PIXELS) as f32 * scale;
        for (row, bits) in glyph(character).into_iter().enumerate() {
            let row_y = y + row as f32 * scale;
            for (start, length) in row_runs(bits) {
                rects.push(rect(
                    cell_x + start as f32 * scale,
                    row_y,
                    length as f32 * scale,
                    scale,
                    TEXT_COLOR,
                ));
            }
        }
    }
    rects
}

/// The width of `text` at `scale` window pixels per font pixel.
fn text_width(text: &str, scale: f32) -> f32 {
    (text.chars().count() * GLYPH_PIXELS) as f32 * scale
}

/// The overlay of a panel with these lines of text: a translucent background rectangle first,
/// then the text on top, at the top-left corner of the window. No lines give no rectangles.
pub fn panel(lines: &[String]) -> Vec<OverlayRect> {
    let Some(longest) = lines.iter().map(|line| line.chars().count()).max() else {
        return Vec::new();
    };
    let line_pixels = GLYPH_PIXELS + LINE_GAP_PIXELS;
    let text_width = (longest * GLYPH_PIXELS) as f32 * TEXT_SCALE;
    // The last line has no gap below it.
    let text_height = (lines.len() * line_pixels - LINE_GAP_PIXELS) as f32 * TEXT_SCALE;

    let mut rects = vec![rect(
        PANEL_MARGIN,
        PANEL_MARGIN,
        text_width + 2.0 * PANEL_PADDING,
        text_height + 2.0 * PANEL_PADDING,
        PANEL_COLOR,
    )];
    let text_x = PANEL_MARGIN + PANEL_PADDING;
    let text_y = PANEL_MARGIN + PANEL_PADDING;
    for (index, line) in lines.iter().enumerate() {
        let line_y = text_y + (index * line_pixels) as f32 * TEXT_SCALE;
        rects.extend(text_rects(line, text_x, line_y));
    }
    rects
}

/// Length of each arm of the crosshair, from its centre to its tip, in window pixels.
const CROSSHAIR_ARM: f32 = 10.0;
/// Thickness of the crosshair's bars, in window pixels. Even, so the bars sit centred on a
/// pixel border and look the same on both sides.
const CROSSHAIR_THICKNESS: f32 = 2.0;
/// Bars in one layer of the crosshair: one horizontal and one vertical.
const CROSSHAIR_BARS_PER_LAYER: usize = 2;
/// Layers of the crosshair: the dark outline, then the white bars over it.
const CROSSHAIR_LAYERS: usize = 2;
/// Extra pixels of dark backing around the white bars, so the crosshair stays visible against
/// bright sky and snow as well as against dark terrain.
const CROSSHAIR_OUTLINE: f32 = 1.0;

/// The crosshair for a window of `width` by `height` pixels: a white plus sign with a dark
/// outline, centred in the window. It marks where the player's reach starts, the block that
/// breaking and placing act on.
pub fn crosshair(width: u32, height: u32) -> Vec<OverlayRect> {
    let centre_x = width as f32 / 2.0;
    let centre_y = height as f32 / 2.0;
    // A bar of `length` by `thickness` centred on the window centre, grown by `grow` all round.
    let bar = |length: f32, thickness: f32, grow: f32, color: [f32; 4]| {
        let (w, h) = (length + 2.0 * grow, thickness + 2.0 * grow);
        rect(centre_x - w / 2.0, centre_y - h / 2.0, w, h, color)
    };
    let length = 2.0 * CROSSHAIR_ARM;
    let layers: [([f32; 4], f32); CROSSHAIR_LAYERS] =
        [(PANEL_COLOR, CROSSHAIR_OUTLINE), (TEXT_COLOR, 0.0)];
    let mut rects = Vec::with_capacity(CROSSHAIR_LAYERS * CROSSHAIR_BARS_PER_LAYER);
    for (color, grow) in layers {
        rects.push(bar(length, CROSSHAIR_THICKNESS, grow, color));
        rects.push(bar(CROSSHAIR_THICKNESS, length, grow, color));
    }
    rects
}

/// The text of the menu's title.
const MENU_TITLE: &str = "Paused";
/// Window pixels per font pixel of the menu's title.
const MENU_TITLE_SCALE: f32 = 4.0;
/// Window pixels per font pixel of the button labels.
const MENU_LABEL_SCALE: f32 = 3.0;
/// Space left and right of the longest label inside a button, in window pixels.
const MENU_BUTTON_PADDING: f32 = 48.0;
/// Width of every button, in window pixels: the longest label plus the padding on both sides,
/// so a new button with a longer label widens them all. Not scaled by the display's DPI, like
/// the rest of the overlay.
const MENU_BUTTON_WIDTH: f32 = menu_button_width();
/// Height of every button, in window pixels.
const MENU_BUTTON_HEIGHT: f32 = 48.0;
/// Space between two buttons, in window pixels.
const MENU_BUTTON_GAP: f32 = 16.0;
/// Space between the title and the first button, in window pixels.
const MENU_TITLE_GAP: f32 = 40.0;
/// Dims the game behind the menu: black, mostly opaque, so the menu reads at once while the
/// world stays faintly visible.
const MENU_DIM_COLOR: [f32; 4] = [0.0, 0.0, 0.0, 0.6];
/// A button that is not selected: dark grey.
const MENU_BUTTON_COLOR: [f32; 4] = [0.15, 0.15, 0.15, 0.9];
/// The selected button (by key or by the mouse): lighter, with a blue tint.
const MENU_BUTTON_SELECTED_COLOR: [f32; 4] = [0.3, 0.35, 0.6, 0.95];

/// The width of the widest button label at the label scale, plus the padding on both sides.
const fn menu_button_width() -> f32 {
    let mut longest = 0;
    let mut index = 0;
    while index < MenuButton::ALL.len() {
        let length = button_label(MenuButton::ALL[index]).len();
        if length > longest {
            longest = length;
        }
        index += 1;
    }
    (longest * GLYPH_PIXELS) as f32 * MENU_LABEL_SCALE + 2.0 * MENU_BUTTON_PADDING
}

/// A rectangle in window pixels that the mouse can hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HitBox {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub width: f32,
    /// Height.
    pub height: f32,
}

impl HitBox {
    /// Whether the point `(x, y)` is inside; the left and top edges count, the right and
    /// bottom edges do not, so two touching boxes never both hit.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }
}

/// The hit box of every menu button, in the order of [`MenuButton::ALL`].
pub type MenuButtons = [HitBox; MenuButton::ALL.len()];

/// The button under the point `(x, y)` in window pixels, if any.
pub fn button_at(buttons: &MenuButtons, x: f32, y: f32) -> Option<MenuButton> {
    MenuButton::ALL
        .into_iter()
        .zip(buttons)
        .find(|(_, hit_box)| hit_box.contains(x, y))
        .map(|(button, _)| button)
}

/// Whole pixels, so the edges stay sharp on odd window sizes.
fn centred(outer: f32, inner: f32) -> f32 {
    ((outer - inner) / 2.0).floor()
}

/// The height of the title, the gap and the buttons together.
fn menu_block_height() -> f32 {
    let button_count = MenuButton::ALL.len() as f32;
    let title_height = GLYPH_PIXELS as f32 * MENU_TITLE_SCALE;
    let buttons_height = button_count * MENU_BUTTON_HEIGHT + (button_count - 1.0) * MENU_BUTTON_GAP;
    title_height + MENU_TITLE_GAP + buttons_height
}

/// The top of the title for a window `height` pixels high.
fn menu_top(height: f32) -> f32 {
    centred(height, menu_block_height())
}

/// Where the menu's buttons are in a window of `width` by `height` pixels. Cheap (no text
/// is laid out), so the mouse can ask on every move; [`menu`] draws from the same boxes, so
/// what is clicked is what is seen.
pub fn menu_buttons(width: u32, height: u32) -> MenuButtons {
    let (width, height) = (width as f32, height as f32);
    let title_height = GLYPH_PIXELS as f32 * MENU_TITLE_SCALE;
    let x = centred(width, MENU_BUTTON_WIDTH);
    let first_y = menu_top(height) + title_height + MENU_TITLE_GAP;
    std::array::from_fn(|index| HitBox {
        x,
        y: first_y + index as f32 * (MENU_BUTTON_HEIGHT + MENU_BUTTON_GAP),
        width: MENU_BUTTON_WIDTH,
        height: MENU_BUTTON_HEIGHT,
    })
}

/// The label of a menu button.
const fn button_label(button: MenuButton) -> &'static str {
    match button {
        MenuButton::Resume => "Resume",
        MenuButton::Settings => "Settings",
        MenuButton::Quit => "Quit",
    }
}

/// The title of the settings page.
const SETTINGS_TITLE: &str = "Settings";
/// The label of the settings page's back button.
const BACK_LABEL: &str = "Back";
/// The label of the settings page's button that opens the shader pack page; no longer than the
/// main page's labels, which set the button width.
const SHADER_PACKS_LABEL: &str = "Shaders";
/// Window pixels per font pixel of a slider's label line.
const SLIDER_LABEL_SCALE: f32 = 2.0;
/// Width of a slider's track, in window pixels.
const SLIDER_TRACK_WIDTH: f32 = 480.0;
/// Height of a slider's track, in window pixels.
const SLIDER_TRACK_HEIGHT: f32 = 24.0;
/// Space between a slider's label and its track, in window pixels.
const SLIDER_LABEL_GAP: f32 = 8.0;
/// Width of a slider's knob, in window pixels.
const SLIDER_KNOB_WIDTH: f32 = 12.0;
/// How far the highlight of the selected slider row reaches past the row, in window pixels:
/// half the gap between two rows, so highlights never touch.
const SLIDER_HIGHLIGHT_PADDING: f32 = MENU_BUTTON_GAP / 2.0;
/// The empty part of a track: dark grey.
const SLIDER_TRACK_COLOR: [f32; 4] = [0.15, 0.15, 0.15, 0.9];
/// The filled part of a track, left of the knob: the selected-button blue.
const SLIDER_FILL_COLOR: [f32; 4] = [0.3, 0.35, 0.6, 0.95];
/// The knob: opaque white.
const SLIDER_KNOB_COLOR: [f32; 4] = TEXT_COLOR;
/// A slider row's height: its label line and the track below it.
const SLIDER_ROW_HEIGHT: f32 =
    GLYPH_PIXELS as f32 * SLIDER_LABEL_SCALE + SLIDER_LABEL_GAP + SLIDER_TRACK_HEIGHT;

/// The hit box of every settings row in the order of [`SettingsRow::ALL`] (the sliders include
/// their label line, the back button is the button), and the track of every slider.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettingsLayout {
    /// Where a row reacts to the mouse.
    pub rows: [HitBox; SettingsRow::ALL.len()],
    /// The track of each slider, in the order of the slider rows.
    pub tracks: [HitBox; SettingsRow::SLIDER_COUNT],
}

/// The buttons of the settings page, below its sliders.
const SETTINGS_BUTTON_COUNT: usize = SettingsRow::ALL.len() - SettingsRow::SLIDER_COUNT;

/// The height of the settings page's title, the sliders and the buttons together.
fn settings_block_height() -> f32 {
    let sliders = SettingsRow::SLIDER_COUNT as f32;
    let buttons = SETTINGS_BUTTON_COUNT as f32;
    GLYPH_PIXELS as f32 * MENU_TITLE_SCALE
        + MENU_TITLE_GAP
        + sliders * (SLIDER_ROW_HEIGHT + MENU_BUTTON_GAP)
        + buttons * MENU_BUTTON_HEIGHT
        + (buttons - 1.0) * MENU_BUTTON_GAP
}

/// The label of a button row of the settings page.
const fn settings_button_label(row: SettingsRow) -> &'static str {
    match row {
        SettingsRow::ShaderPacks => SHADER_PACKS_LABEL,
        _ => BACK_LABEL,
    }
}

/// Where the settings rows are in a window of `width` by `height` pixels.
pub fn settings_layout(width: u32, height: u32) -> SettingsLayout {
    let (width, height) = (width as f32, height as f32);
    let top = centred(height, settings_block_height());
    let first_y = top + GLYPH_PIXELS as f32 * MENU_TITLE_SCALE + MENU_TITLE_GAP;
    let slider_x = centred(width, SLIDER_TRACK_WIDTH);
    let label_height = GLYPH_PIXELS as f32 * SLIDER_LABEL_SCALE + SLIDER_LABEL_GAP;
    let slider_y = |index: usize| first_y + index as f32 * (SLIDER_ROW_HEIGHT + MENU_BUTTON_GAP);
    let button_y = |index: usize| {
        slider_y(SettingsRow::SLIDER_COUNT)
            + (index - SettingsRow::SLIDER_COUNT) as f32 * (MENU_BUTTON_HEIGHT + MENU_BUTTON_GAP)
    };
    let rows = std::array::from_fn(|index| {
        if index < SettingsRow::SLIDER_COUNT {
            HitBox {
                x: slider_x,
                y: slider_y(index),
                width: SLIDER_TRACK_WIDTH,
                height: SLIDER_ROW_HEIGHT,
            }
        } else {
            HitBox {
                x: centred(width, MENU_BUTTON_WIDTH),
                y: button_y(index),
                width: MENU_BUTTON_WIDTH,
                height: MENU_BUTTON_HEIGHT,
            }
        }
    });
    let tracks = std::array::from_fn(|index| HitBox {
        x: slider_x,
        y: slider_y(index) + label_height,
        width: SLIDER_TRACK_WIDTH,
        height: SLIDER_TRACK_HEIGHT,
    });
    SettingsLayout { rows, tracks }
}

/// The settings row under the point `(x, y)` in window pixels, if any.
pub fn settings_row_at(layout: &SettingsLayout, x: f32, y: f32) -> Option<SettingsRow> {
    SettingsRow::ALL
        .into_iter()
        .zip(&layout.rows)
        .find(|(_, hit_box)| hit_box.contains(x, y))
        .map(|(row, _)| row)
}

/// Where along `track` the window pixel column `x` is, 0 (left edge or beyond) to 1 (right
/// edge or beyond): a drag may leave the track sideways and still holds the slider.
pub fn track_fraction(track: &HitBox, x: f32) -> f32 {
    ((x - track.x) / track.width).clamp(0.0, 1.0)
}

/// What the settings page shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettingsView {
    /// The horizon in blocks and where it sits on its slider, 0 to 1.
    pub horizon: (i32, f32),
    /// The full-detail radius in chunks and where it sits on its slider, 0 to 1.
    pub view_radius: (i32, f32),
    /// The selected row.
    pub selected: SettingsRow,
}

/// The settings page: the dimmed window, the title, a slider with its current value for every
/// slider row and the back button, the selected row highlighted.
pub fn settings_menu(width: u32, height: u32, view: &SettingsView) -> Vec<OverlayRect> {
    let layout = settings_layout(width, height);
    let (width, height) = (width as f32, height as f32);
    let mut rects = vec![rect(0.0, 0.0, width, height, MENU_DIM_COLOR)];
    let title_x = centred(width, text_width(SETTINGS_TITLE, MENU_TITLE_SCALE));
    rects.extend(text_rects_scaled(
        SETTINGS_TITLE,
        title_x,
        centred(height, settings_block_height()),
        MENU_TITLE_SCALE,
    ));
    let sliders = [
        (
            format!("Draw distance: {} blocks", view.horizon.0),
            view.horizon.1,
        ),
        (
            format!("Full detail: {} chunks", view.view_radius.0),
            view.view_radius.1,
        ),
    ];
    for (index, (label, fraction)) in sliders.iter().enumerate() {
        let row = layout.rows[index];
        let track = layout.tracks[index];
        let selected = view.selected == SettingsRow::ALL[index];
        if selected {
            rects.push(rect(
                row.x - SLIDER_HIGHLIGHT_PADDING,
                row.y - SLIDER_HIGHLIGHT_PADDING,
                row.width + 2.0 * SLIDER_HIGHLIGHT_PADDING,
                row.height + 2.0 * SLIDER_HIGHLIGHT_PADDING,
                MENU_BUTTON_COLOR,
            ));
        }
        rects.extend(text_rects_scaled(label, row.x, row.y, SLIDER_LABEL_SCALE));
        rects.push(rect(
            track.x,
            track.y,
            track.width,
            track.height,
            SLIDER_TRACK_COLOR,
        ));
        let knob_x = track.x + fraction * (track.width - SLIDER_KNOB_WIDTH);
        rects.push(rect(
            track.x,
            track.y,
            knob_x - track.x,
            track.height,
            SLIDER_FILL_COLOR,
        ));
        rects.push(rect(
            knob_x,
            track.y,
            SLIDER_KNOB_WIDTH,
            track.height,
            SLIDER_KNOB_COLOR,
        ));
    }
    for row in &SettingsRow::ALL[SettingsRow::SLIDER_COUNT..] {
        let button = layout.rows[row.index()];
        let color = if view.selected == *row {
            MENU_BUTTON_SELECTED_COLOR
        } else {
            MENU_BUTTON_COLOR
        };
        rects.push(rect(button.x, button.y, button.width, button.height, color));
        let label = settings_button_label(*row);
        let label_x = button.x + centred(button.width, text_width(label, MENU_LABEL_SCALE));
        let label_y = button.y + centred(button.height, GLYPH_PIXELS as f32 * MENU_LABEL_SCALE);
        rects.extend(text_rects_scaled(label, label_x, label_y, MENU_LABEL_SCALE));
    }
    rects
}

/// The title of the shader pack page.
const PACK_TITLE: &str = "Shader pack";
/// Width of a row of the shader pack page, in window pixels: as wide as a slider track.
const PACK_ROW_WIDTH: f32 = SLIDER_TRACK_WIDTH;
/// Height of a row of the shader pack page, in window pixels.
const PACK_ROW_HEIGHT: f32 = 32.0;
/// Space between two rows of the shader pack page, in window pixels.
const PACK_ROW_GAP: f32 = 8.0;
/// Space between a row's left edge and its label, in window pixels.
const PACK_ROW_PADDING: f32 = 12.0;
/// Window pixels per font pixel of a row's label and of a note.
const PACK_TEXT_SCALE: f32 = 2.0;
/// The notes under the rows (skipped effects, refused packs): a warm yellow, so they read as
/// warnings.
const NOTE_COLOR: [f32; 4] = [1.0, 0.85, 0.4, 1.0];
/// The most notes shown; more are cut, the console has them all.
const MAX_NOTE_LINES: usize = 8;
/// Marks a note cut to the window's width.
const ELLIPSIS: &str = "...";

/// What the shader pack page shows.
#[derive(Clone, Debug, PartialEq)]
pub struct PackView {
    /// The label of every row, top to bottom; the back button last.
    pub rows: Vec<String>,
    /// The selected row.
    pub selected: usize,
    /// Warnings to show under the rows, one per item (only their first line is shown).
    pub notes: Vec<String>,
}

/// The notes as drawn in a window `width` pixels wide: the first line of each, cut to the
/// window with [`ELLIPSIS`], at most [`MAX_NOTE_LINES`].
fn note_lines(notes: &[String], width: u32) -> Vec<String> {
    let cell = GLYPH_PIXELS as f32 * PACK_TEXT_SCALE;
    let fits = ((width as f32 - 2.0 * PANEL_MARGIN) / cell).max(0.0) as usize;
    notes
        .iter()
        .take(MAX_NOTE_LINES)
        .map(|note| {
            let first = note.lines().next().unwrap_or_default();
            if first.chars().count() <= fits {
                first.to_owned()
            } else {
                let kept = fits.saturating_sub(ELLIPSIS.len());
                first.chars().take(kept).collect::<String>() + ELLIPSIS
            }
        })
        .collect()
}

/// The height of one note line.
fn note_line_height() -> f32 {
    (GLYPH_PIXELS + LINE_GAP_PIXELS) as f32 * PACK_TEXT_SCALE
}

/// The top of the shader pack page's title: the title, the rows and the notes centred.
fn pack_top(height: f32, rows: usize, notes: usize) -> f32 {
    let rows = rows as f32;
    let mut block = GLYPH_PIXELS as f32 * MENU_TITLE_SCALE
        + MENU_TITLE_GAP
        + rows * PACK_ROW_HEIGHT
        + (rows - 1.0).max(0.0) * PACK_ROW_GAP;
    if notes > 0 {
        block += MENU_BUTTON_GAP + notes as f32 * note_line_height();
    }
    centred(height, block)
}

/// The hit box of every row of the shader pack page in a window of `width` by `height` pixels.
pub fn pack_layout(width: u32, height: u32, view: &PackView) -> Vec<HitBox> {
    let notes = note_lines(&view.notes, width).len();
    let (width, height) = (width as f32, height as f32);
    let first_y = pack_top(height, view.rows.len(), notes)
        + GLYPH_PIXELS as f32 * MENU_TITLE_SCALE
        + MENU_TITLE_GAP;
    (0..view.rows.len())
        .map(|index| HitBox {
            x: centred(width, PACK_ROW_WIDTH),
            y: first_y + index as f32 * (PACK_ROW_HEIGHT + PACK_ROW_GAP),
            width: PACK_ROW_WIDTH,
            height: PACK_ROW_HEIGHT,
        })
        .collect()
}

/// The row of the shader pack page under the point `(x, y)`, if any.
pub fn pack_row_at(rows: &[HitBox], x: f32, y: f32) -> Option<usize> {
    rows.iter().position(|hit_box| hit_box.contains(x, y))
}

/// The shader pack page: the dimmed window, the title, a row per label (the selected one
/// highlighted) and the notes below in [`NOTE_COLOR`].
pub fn pack_menu(width: u32, height: u32, view: &PackView) -> Vec<OverlayRect> {
    let rows = pack_layout(width, height, view);
    let notes = note_lines(&view.notes, width);
    let (width_px, height_px) = (width as f32, height as f32);
    let mut rects = vec![rect(0.0, 0.0, width_px, height_px, MENU_DIM_COLOR)];
    rects.extend(text_rects_scaled(
        PACK_TITLE,
        centred(width_px, text_width(PACK_TITLE, MENU_TITLE_SCALE)),
        pack_top(height_px, view.rows.len(), notes.len()),
        MENU_TITLE_SCALE,
    ));
    let label_height = GLYPH_PIXELS as f32 * PACK_TEXT_SCALE;
    for (index, (label, hit_box)) in view.rows.iter().zip(&rows).enumerate() {
        let color = if index == view.selected {
            MENU_BUTTON_SELECTED_COLOR
        } else {
            MENU_BUTTON_COLOR
        };
        rects.push(rect(
            hit_box.x,
            hit_box.y,
            hit_box.width,
            hit_box.height,
            color,
        ));
        rects.extend(text_rects_scaled(
            label,
            hit_box.x + PACK_ROW_PADDING,
            hit_box.y + centred(hit_box.height, label_height),
            PACK_TEXT_SCALE,
        ));
    }
    let below = rows.last().map_or(0.0, |last| last.y + last.height) + MENU_BUTTON_GAP;
    for (index, note) in notes.iter().enumerate() {
        let y = below + index as f32 * note_line_height();
        rects.extend(
            text_rects_scaled(note, PANEL_MARGIN, y, PACK_TEXT_SCALE)
                .into_iter()
                .map(|r| OverlayRect {
                    color: NOTE_COLOR,
                    ..r
                }),
        );
    }
    rects
}

/// The pause menu for a window of `width` by `height` pixels: a dimmed full-window rectangle,
/// the title and the buttons, all centred, the `selected` button highlighted. A window
/// smaller than the menu gets a menu that overflows it, never a panic.
pub fn menu(width: u32, height: u32, selected: MenuButton) -> Vec<OverlayRect> {
    let buttons = menu_buttons(width, height);
    let (width, height) = (width as f32, height as f32);
    let mut rects = vec![rect(0.0, 0.0, width, height, MENU_DIM_COLOR)];
    let title_x = centred(width, text_width(MENU_TITLE, MENU_TITLE_SCALE));
    rects.extend(text_rects_scaled(
        MENU_TITLE,
        title_x,
        menu_top(height),
        MENU_TITLE_SCALE,
    ));
    let label_height = GLYPH_PIXELS as f32 * MENU_LABEL_SCALE;
    for (button, hit_box) in MenuButton::ALL.into_iter().zip(buttons) {
        let color = if button == selected {
            MENU_BUTTON_SELECTED_COLOR
        } else {
            MENU_BUTTON_COLOR
        };
        rects.push(rect(
            hit_box.x,
            hit_box.y,
            hit_box.width,
            hit_box.height,
            color,
        ));
        let label = button_label(button);
        let label_x = hit_box.x + centred(hit_box.width, text_width(label, MENU_LABEL_SCALE));
        let label_y = hit_box.y + centred(hit_box.height, label_height);
        rects.extend(text_rects_scaled(label, label_x, label_y, MENU_LABEL_SCALE));
    }
    rects
}

/// One line of the panel: a label, padded to a fixed column, and its value.
fn line(label: &str, value: impl std::fmt::Display) -> String {
    format!("{label:<LABEL_WIDTH$}{value}")
}

/// The GPU time of the chunk pass, the water pass and the overlay of the latest measured frame
/// (not averaged, so it flickers more than the `GPU` line), or `n/a`.
pub(crate) fn pass_times(stats: &RenderStats) -> String {
    match (
        stats.gpu_chunk_time,
        stats.gpu_water_time,
        stats.gpu_overlay_time,
    ) {
        (Some(chunks), Some(water), Some(overlay)) => format!(
            "chunks {:.2} ms, water {:.2} ms, overlay {:.2} ms",
            millis(chunks),
            millis(water),
            millis(overlay)
        ),
        _ => "n/a".to_owned(),
    }
}

/// The short name of a block for the panel: the registry name without its `mod:` prefix, since
/// the panel is narrow and the mod is rarely what the player wants to read.
pub fn block_label(registry_name: &str) -> &str {
    registry_name
        .split_once(NAMESPACE_SEPARATOR)
        .map_or(registry_name, |(_, name)| name)
}

/// The text of the panel: the frame figures, what is drawn, how far streaming has come, and
/// how to use the keys. `selected_block` is the registry name of the block the place key puts
/// down. `summary` is `None` until the first frames have been measured.
pub fn lines(
    summary: Option<&Summary>,
    stats: &RenderStats,
    stream: &StreamStats,
    frame_limit: bool,
    selected_block: &str,
) -> Vec<String> {
    let mut lines = Vec::new();
    match summary {
        Some(summary) => {
            let average_frame = millis(summary.covered) / summary.frames as f64;
            lines.push(line("FPS", format!("{:.0}", summary.average_fps)));
            lines.push(line(
                LOW_1_PERCENT_LABEL,
                format!("{:.0}", summary.low_1_percent),
            ));
            lines.push(line(
                LOW_0_1_PERCENT_LABEL,
                format!("{:.0}", summary.low_0_1_percent),
            ));
            lines.push(line(
                "Frame",
                format!(
                    "{:.2} ms avg, {:.1} ms worst",
                    average_frame,
                    millis(summary.worst_interval)
                ),
            ));
            lines.push(line(
                "Work",
                format!(
                    "{:.2} ms avg, {:.1} ms worst",
                    millis(summary.average_work),
                    millis(summary.worst_work)
                ),
            ));
            // The GPU time is an upper bound (decision 0008), so the panel says so.
            lines.push(line(
                "GPU",
                summary.average_gpu.map_or_else(
                    || "n/a".to_owned(),
                    |gpu| format!("<= {:.2} ms", millis(gpu)),
                ),
            ));
            lines.push(line("Passes", pass_times(stats)));
            // The counts are only meaningful once frames have been drawn.
            lines.push(line(
                "Drawn",
                format!(
                    "{} meshes, {} triangles",
                    stats.meshes_drawn, stats.triangles
                ),
            ));
        }
        None => lines.push(line("FPS", "measuring...")),
    }
    lines.push(line(
        "Columns",
        format!("loaded {}  queued {}", stream.loaded, stream.queued),
    ));
    lines.push(line(
        "Tiles",
        format!(
            "loaded {}  queued {}",
            stream.tiles_loaded, stream.tiles_queued
        ),
    ));
    lines.push(line("Limit", if frame_limit { "on" } else { "off" }));
    lines.push(line("Keys", "Esc menu, L limit, F3 panel"));
    lines.push(line("Edit", "click break, F place"));
    lines.push(line(
        "Place",
        format!(
            "{} ({FIRST_SLOT_KEY}-{SLOT_KEYS} / wheel)",
            block_label(selected_block)
        ),
    ));
    lines
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// The block the tests show as selected.
    const SELECTED: &str = "base:stone";

    /// [`super::lines`] with the selected block of the tests, for the many tests that do not
    /// care which block it is.
    fn lines(
        summary: Option<&Summary>,
        stats: &RenderStats,
        stream: &StreamStats,
        frame_limit: bool,
    ) -> Vec<String> {
        super::lines(summary, stats, stream, frame_limit, SELECTED)
    }

    #[test]
    fn the_place_line_names_the_selected_block_and_the_keys() {
        let text = super::lines(
            None,
            &RenderStats::default(),
            &StreamStats::default(),
            false,
            "base:cobblestone",
        )
        .join("\n");
        assert!(
            text.contains("Place    cobblestone (1-9 / wheel)"),
            "{text}"
        );
        assert!(text.contains("Edit     click break, F place"), "{text}");
    }

    #[test]
    fn the_place_line_changes_with_the_selection() {
        let line = |name| {
            super::lines(
                None,
                &RenderStats::default(),
                &StreamStats::default(),
                false,
                name,
            )
        };
        assert_ne!(line("base:sand"), line("base:planks"));
    }

    #[test]
    fn a_block_label_drops_the_mod_prefix() {
        assert_eq!(block_label("base:stone"), "stone");
        assert_eq!(block_label("mymod:red_brick"), "red_brick");
        assert_eq!(block_label("bare"), "bare");
    }

    #[test]
    fn the_crosshair_is_centred_and_symmetric() {
        for (width, height) in [(1280_u32, 720_u32), (801, 601)] {
            let rects = crosshair(width, height);
            assert_eq!(rects.len(), 4);
            for r in &rects {
                assert_eq!(r.x + r.width / 2.0, width as f32 / 2.0);
                assert_eq!(r.y + r.height / 2.0, height as f32 / 2.0);
            }
        }
    }

    #[test]
    fn the_crosshair_has_a_dark_outline_below_white_bars() {
        let rects = crosshair(1000, 1000);
        // The outline bars come first, so the white ones are drawn over them, and are bigger.
        assert_eq!(rects[0].color, PANEL_COLOR);
        assert_eq!(rects[2].color, TEXT_COLOR);
        assert!(rects[0].width > rects[2].width);
        assert_eq!(rects[2].width, 2.0 * CROSSHAIR_ARM);
        assert_eq!(rects[2].height, CROSSHAIR_THICKNESS);
        assert_eq!(rects[3].width, CROSSHAIR_THICKNESS);
        assert_eq!(rects[3].height, 2.0 * CROSSHAIR_ARM);
    }

    #[test]
    fn a_zero_size_window_gives_finite_rectangles() {
        for r in crosshair(0, 0) {
            assert!([r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite()));
        }
    }

    const MS: Duration = Duration::from_millis(1);

    fn summary() -> Summary {
        Summary {
            frames: 100,
            covered: 500 * MS,
            average_fps: 200.0,
            low_1_percent: 150.0,
            low_0_1_percent: 100.0,
            worst_interval: 10 * MS,
            average_work: MS,
            worst_work: 4 * MS,
            average_gpu: Some(2 * MS),
        }
    }

    #[test]
    fn runs_are_found_in_a_row_of_pixels() {
        assert_eq!(row_runs(0x00), vec![]);
        assert_eq!(row_runs(0xFF), vec![(0, 8)]);
        // The top row of the letter F: the seven lowest bits, starting at the left edge.
        assert_eq!(row_runs(0x7F), vec![(0, 7)]);
        // The second row of the F: a stem two pixels wide on the left, a lone pixel on the right.
        assert_eq!(row_runs(0x46), vec![(1, 2), (6, 1)]);
        // The two outer pixels, which the loop has to close at both ends of the cell.
        assert_eq!(row_runs(0x81), vec![(0, 1), (7, 1)]);
    }

    #[test]
    fn a_space_has_no_rectangles_and_a_letter_has_some() {
        assert!(text_rects(" ", 0.0, 0.0).is_empty());
        assert!(!text_rects("A", 0.0, 0.0).is_empty());
    }

    #[test]
    fn the_rectangles_of_a_letter_stay_inside_its_cell() {
        let cell = GLYPH_PIXELS as f32 * TEXT_SCALE;
        for r in text_rects("W", 100.0, 50.0) {
            assert!(r.x >= 100.0 && r.x + r.width <= 100.0 + cell, "{r:?}");
            assert!(r.y >= 50.0 && r.y + r.height <= 50.0 + cell, "{r:?}");
            assert!(r.width > 0.0 && r.height > 0.0);
        }
    }

    #[test]
    fn the_first_row_of_f_is_one_wide_rectangle_at_the_top_left() {
        let rects = text_rects("F", 0.0, 0.0);
        let top = &rects[0];
        assert_eq!((top.x, top.y), (0.0, 0.0));
        assert_eq!((top.width, top.height), (7.0 * TEXT_SCALE, TEXT_SCALE));
    }

    #[test]
    fn the_next_character_starts_one_cell_further_right() {
        let single = text_rects("F", 0.0, 0.0);
        let double = text_rects("FF", 0.0, 0.0);
        assert_eq!(double.len(), single.len() * 2);
        let shift = GLYPH_PIXELS as f32 * TEXT_SCALE;
        assert_eq!(double[single.len()].x, single[0].x + shift);
    }

    #[test]
    fn characters_the_font_lacks_show_as_a_question_mark() {
        assert_eq!(text_rects("\u{00e9}", 0.0, 0.0), text_rects("?", 0.0, 0.0));
        assert_eq!(text_rects("\u{1F600}", 0.0, 0.0), text_rects("?", 0.0, 0.0));
    }

    #[test]
    fn no_lines_make_no_panel() {
        assert!(panel(&[]).is_empty());
    }

    #[test]
    fn the_panel_starts_with_a_translucent_background_that_fits_the_text() {
        let rects = panel(&["AB".to_owned(), "ABCD".to_owned()]);
        let background = rects[0];
        assert_eq!(background.color, PANEL_COLOR);
        assert!(background.color[3] > 0.0 && background.color[3] < 1.0);
        assert_eq!((background.x, background.y), (PANEL_MARGIN, PANEL_MARGIN));
        // Four characters wide (the longest line), two lines high, plus the padding.
        let width = 4.0 * GLYPH_PIXELS as f32 * TEXT_SCALE + 2.0 * PANEL_PADDING;
        let height = (2 * (GLYPH_PIXELS + LINE_GAP_PIXELS) - LINE_GAP_PIXELS) as f32 * TEXT_SCALE
            + 2.0 * PANEL_PADDING;
        assert_eq!((background.width, background.height), (width, height));
        for r in &rects[1..] {
            assert_eq!(r.color, TEXT_COLOR);
            assert!(r.x >= background.x && r.x + r.width <= background.x + background.width);
            assert!(r.y >= background.y && r.y + r.height <= background.y + background.height);
        }
    }

    #[test]
    fn the_second_line_sits_below_the_first() {
        let one = panel(&["F".to_owned()]);
        let two = panel(&["F".to_owned(), "F".to_owned()]);
        let per_line = one.len() - 1;
        let first = two[1];
        let second = two[1 + per_line];
        let line_step = (GLYPH_PIXELS + LINE_GAP_PIXELS) as f32 * TEXT_SCALE;
        assert_eq!(second.y, first.y + line_step);
        assert_eq!(second.x, first.x);
    }

    #[test]
    fn the_lines_show_the_figures() {
        let text = lines(
            Some(&summary()),
            &RenderStats::default(),
            &StreamStats::default(),
            false,
        )
        .join("\n");
        assert!(text.contains("FPS      200"), "{text}");
        assert!(text.contains("1% low   150"), "{text}");
        assert!(text.contains("0.1% low 100"), "{text}");
        assert!(text.contains("5.00 ms avg, 10.0 ms worst"), "{text}");
        assert!(text.contains("GPU      <= 2.00 ms"), "{text}");
        assert!(text.contains("Limit    off"), "{text}");
    }

    #[test]
    fn an_unknown_gpu_time_shows_as_not_available() {
        let mut figures = summary();
        figures.average_gpu = None;
        let text = lines(
            Some(&figures),
            &RenderStats::default(),
            &StreamStats::default(),
            true,
        )
        .join("\n");
        assert!(text.contains("GPU      n/a"), "{text}");
        assert!(text.contains("Limit    on"), "{text}");
    }

    #[test]
    fn before_the_first_measurement_the_panel_says_so_and_shows_no_counts() {
        let text = lines(
            None,
            &RenderStats::default(),
            &StreamStats::default(),
            false,
        )
        .join("\n");
        assert!(text.contains("measuring"), "{text}");
        assert!(!text.contains("Drawn"), "{text}");
    }

    #[test]
    fn the_drawn_counts_come_from_the_render_stats() {
        let stats = RenderStats {
            meshes_drawn: 289,
            triangles: 1_014_652,
            ..RenderStats::default()
        };
        let text = lines(Some(&summary()), &stats, &StreamStats::default(), false).join("\n");
        assert!(text.contains("289 meshes, 1014652 triangles"), "{text}");
        assert!(text.contains("Passes   n/a"), "{text}");
    }

    #[test]
    fn the_pass_times_come_from_the_render_stats() {
        let stats = RenderStats {
            gpu_chunk_time: Some(Duration::from_micros(1_250)),
            gpu_water_time: Some(Duration::from_micros(170)),
            gpu_overlay_time: Some(Duration::from_micros(30)),
            ..RenderStats::default()
        };
        let text = lines(Some(&summary()), &stats, &StreamStats::default(), false).join("\n");
        assert!(
            text.contains("Passes   chunks 1.25 ms, water 0.17 ms, overlay 0.03 ms"),
            "{text}"
        );
    }

    #[test]
    fn the_streaming_progress_has_a_line_before_the_first_measurement_too() {
        let stream = StreamStats {
            loaded: 120,
            queued: 77,
            tiles_loaded: 640,
            tiles_queued: 3,
            ..StreamStats::default()
        };
        for summary in [Some(summary()), None] {
            let text = lines(summary.as_ref(), &RenderStats::default(), &stream, false).join("\n");
            assert!(text.contains("Columns  loaded 120  queued 77"), "{text}");
            assert!(text.contains("Tiles    loaded 640  queued 3"), "{text}");
        }
    }

    #[test]
    fn the_keys_have_a_line_of_their_own() {
        let text = lines(
            Some(&summary()),
            &RenderStats::default(),
            &StreamStats::default(),
            false,
        )
        .join("\n");
        assert!(
            text.contains("Keys     Esc menu, L limit, F3 panel"),
            "{text}"
        );
        assert!(!text.contains("Limit    off (L"), "{text}");
    }

    #[test]
    fn control_characters_and_non_ascii_show_as_a_question_mark() {
        let question_mark = text_rects("?", 0.0, 0.0);
        assert_eq!(text_rects("\u{1}", 0.0, 0.0), question_mark);
        assert_eq!(text_rects("\u{7f}", 0.0, 0.0), question_mark);
        assert_eq!(text_rects("\u{e9}", 0.0, 0.0), question_mark);
    }

    /// Window sizes the menu must fit: small, usual, and odd ones.
    const WINDOW_SIZES: [(u32, u32); 5] = [
        (640, 480),
        (800, 600),
        (801, 601),
        (1280, 720),
        (2560, 1440),
    ];

    #[test]
    fn the_menu_starts_with_a_dim_rectangle_over_the_whole_window() {
        let dim = menu(1280, 720, MenuButton::Resume)[0];
        assert_eq!(dim.color, MENU_DIM_COLOR);
        assert_eq!(
            (dim.x, dim.y, dim.width, dim.height),
            (0.0, 0.0, 1280.0, 720.0)
        );
    }

    #[test]
    fn the_button_width_fits_the_longest_label_with_padding() {
        let longest = MenuButton::ALL
            .into_iter()
            .map(|button| text_width(button_label(button), MENU_LABEL_SCALE))
            .fold(0.0, f32::max);
        assert_eq!(MENU_BUTTON_WIDTH, longest + 2.0 * MENU_BUTTON_PADDING);
    }

    #[test]
    fn the_buttons_are_centred_horizontally_and_stacked_in_order() {
        for (width, height) in WINDOW_SIZES {
            let buttons = menu_buttons(width, height);
            for hit_box in &buttons {
                let centre = hit_box.x + hit_box.width / 2.0;
                assert!(
                    (centre - width as f32 / 2.0).abs() <= 0.5,
                    "{width}x{height}"
                );
                assert_eq!(hit_box.width, MENU_BUTTON_WIDTH);
                assert_eq!(hit_box.height, MENU_BUTTON_HEIGHT);
            }
            for pair in buttons.windows(2) {
                assert_eq!(pair[1].y, pair[0].y + MENU_BUTTON_HEIGHT + MENU_BUTTON_GAP);
            }
        }
    }

    #[test]
    fn the_whole_menu_is_centred_vertically() {
        for (width, height) in WINDOW_SIZES {
            let top = menu_top(height as f32);
            let last = menu_buttons(width, height)[MenuButton::ALL.len() - 1];
            let below = height as f32 - (last.y + last.height);
            assert!(
                (top - below).abs() <= 1.0,
                "{width}x{height}: {top} {below}"
            );
        }
    }

    #[test]
    fn the_title_sits_above_the_first_button() {
        let title_height = GLYPH_PIXELS as f32 * MENU_TITLE_SCALE;
        let top = menu_top(720.0);
        let first = menu_buttons(1280, 720)[0];
        assert_eq!(first.y, top + title_height + MENU_TITLE_GAP);
        // The title's rectangles lie between the top and the first button.
        let rects = menu(1280, 720, MenuButton::Resume);
        let title: Vec<_> = rects
            .iter()
            .filter(|r| r.color == TEXT_COLOR && r.y < first.y)
            .collect();
        assert!(!title.is_empty());
        for r in title {
            assert!(r.y >= top && r.y + r.height <= top + title_height, "{r:?}");
        }
    }

    #[test]
    fn the_hit_boxes_lie_inside_the_window() {
        for (width, height) in WINDOW_SIZES {
            for hit_box in menu_buttons(width, height) {
                assert!(hit_box.x >= 0.0 && hit_box.y >= 0.0, "{width}x{height}");
                assert!(
                    hit_box.x + hit_box.width <= width as f32,
                    "{width}x{height}"
                );
                assert!(
                    hit_box.y + hit_box.height <= height as f32,
                    "{width}x{height}"
                );
            }
        }
    }

    /// The fill rectangle drawn for `hit_box`, if the menu has one.
    fn fill_of(rects: &[OverlayRect], hit_box: &HitBox) -> Option<OverlayRect> {
        rects.iter().copied().find(|r| {
            (r.x, r.y, r.width, r.height) == (hit_box.x, hit_box.y, hit_box.width, hit_box.height)
        })
    }

    #[test]
    fn the_hit_boxes_are_the_drawn_buttons() {
        let rects = menu(1280, 720, MenuButton::Quit);
        for hit_box in menu_buttons(1280, 720) {
            assert!(fill_of(&rects, &hit_box).is_some(), "{hit_box:?}");
        }
    }

    #[test]
    fn a_click_finds_the_button_under_it() {
        let buttons = menu_buttons(1280, 720);
        for (button, hit_box) in MenuButton::ALL.into_iter().zip(buttons) {
            assert_eq!(
                button_at(&buttons, hit_box.x + 1.0, hit_box.y + 1.0),
                Some(button)
            );
            let (x, y) = (
                hit_box.x + hit_box.width - 1.0,
                hit_box.y + hit_box.height - 1.0,
            );
            assert_eq!(button_at(&buttons, x, y), Some(button));
        }
    }

    #[test]
    fn clicks_outside_the_buttons_find_nothing() {
        let buttons = menu_buttons(1280, 720);
        let [first, second, _] = buttons;
        assert_eq!(button_at(&buttons, 0.0, 0.0), None);
        // The right and bottom edges are outside; the gap between the buttons is too.
        assert_eq!(
            button_at(&buttons, first.x + first.width, first.y + 1.0),
            None
        );
        assert_eq!(button_at(&buttons, first.x - 1.0, first.y + 1.0), None);
        assert_eq!(button_at(&buttons, first.x + 1.0, first.y - 1.0), None);
        assert_eq!(
            button_at(&buttons, first.x + 1.0, first.y + first.height),
            None
        );
        assert!(first.y + first.height < second.y);
    }

    #[test]
    fn only_the_selected_button_is_highlighted() {
        for selected in MenuButton::ALL {
            let rects = menu(1280, 720, selected);
            for (button, hit_box) in MenuButton::ALL.into_iter().zip(menu_buttons(1280, 720)) {
                let expected = if button == selected {
                    MENU_BUTTON_SELECTED_COLOR
                } else {
                    MENU_BUTTON_COLOR
                };
                assert_eq!(fill_of(&rects, &hit_box).map(|r| r.color), Some(expected));
            }
        }
    }

    #[test]
    fn the_labels_stay_inside_their_buttons() {
        let rects = menu(1280, 720, MenuButton::Resume);
        for hit_box in menu_buttons(1280, 720) {
            let inside: Vec<_> = rects
                .iter()
                .filter(|r| r.color == TEXT_COLOR)
                .filter(|r| hit_box.contains(r.x, r.y))
                .collect();
            assert!(!inside.is_empty());
            for r in inside {
                assert!(r.x + r.width <= hit_box.x + hit_box.width, "{r:?}");
                assert!(r.y + r.height <= hit_box.y + hit_box.height, "{r:?}");
            }
        }
    }

    #[test]
    fn a_zero_size_window_gives_a_finite_menu() {
        for (width, height) in [(0, 0), (0, 100), (100, 0), (1, 1)] {
            for r in &menu(width, height, MenuButton::Quit) {
                assert!([r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite()));
            }
            for hit_box in menu_buttons(width, height) {
                assert!([hit_box.x, hit_box.y].iter().all(|v| v.is_finite()));
            }
        }
    }

    #[test]
    fn the_menu_text_is_drawable_ascii() {
        assert!(MENU_TITLE.is_ascii());
        for button in MenuButton::ALL {
            assert!(button_label(button).is_ascii());
        }
    }

    fn settings_view(selected: SettingsRow) -> SettingsView {
        SettingsView {
            horizon: (2048, 0.5),
            view_radius: (8, 0.5),
            selected,
        }
    }

    #[test]
    fn slider_tracks_sit_inside_their_rows_and_rows_do_not_overlap() {
        let layout = settings_layout(1280, 720);
        for (track, row) in layout.tracks.iter().zip(&layout.rows) {
            assert!(track.x >= row.x && track.x + track.width <= row.x + row.width);
            assert!(track.y >= row.y && track.y + track.height <= row.y + row.height);
        }
        for pair in layout.rows.windows(2) {
            assert!(pair[0].y + pair[0].height <= pair[1].y, "{pair:?}");
        }
    }

    #[test]
    fn the_settings_page_is_centred_vertically() {
        for height in [600_u32, 720, 1081] {
            let layout = settings_layout(1280, height);
            let top_gap =
                layout.rows[0].y - GLYPH_PIXELS as f32 * MENU_TITLE_SCALE - MENU_TITLE_GAP;
            let last = layout.rows[SettingsRow::ALL.len() - 1];
            let bottom_gap = height as f32 - (last.y + last.height);
            assert!(
                (top_gap - bottom_gap).abs() <= 1.0,
                "{top_gap} {bottom_gap}"
            );
        }
    }

    #[test]
    fn the_mouse_finds_the_row_under_it() {
        let layout = settings_layout(1280, 720);
        for (row, hit_box) in SettingsRow::ALL.into_iter().zip(layout.rows) {
            let (x, y) = (hit_box.x + 1.0, hit_box.y + 1.0);
            assert_eq!(settings_row_at(&layout, x, y), Some(row));
        }
        assert_eq!(settings_row_at(&layout, 0.0, 0.0), None);
    }

    #[test]
    fn a_drag_maps_the_pixel_to_a_fraction_and_holds_beyond_the_ends() {
        let track = settings_layout(1280, 720).tracks[0];
        assert_eq!(track_fraction(&track, track.x), 0.0);
        assert_eq!(track_fraction(&track, track.x + track.width), 1.0);
        assert_eq!(track_fraction(&track, track.x + track.width / 2.0), 0.5);
        assert_eq!(track_fraction(&track, track.x - 100.0), 0.0);
        assert_eq!(track_fraction(&track, track.x + track.width + 100.0), 1.0);
    }

    #[test]
    fn the_knob_stays_inside_the_track_at_both_ends() {
        let layout = settings_layout(1280, 720);
        for fraction in [0.0, 1.0] {
            let view = SettingsView {
                horizon: (0, fraction),
                view_radius: (0, fraction),
                selected: SettingsRow::Back,
            };
            let track = layout.tracks[0];
            let knobs: Vec<_> = settings_menu(1280, 720, &view)
                .into_iter()
                .filter(|r| {
                    r.color == SLIDER_KNOB_COLOR && r.height == track.height && r.y == track.y
                })
                .collect();
            assert_eq!(knobs.len(), 1);
            let knob = knobs[0];
            assert!(knob.x >= track.x && knob.x + knob.width <= track.x + track.width);
        }
    }

    #[test]
    fn the_settings_page_shows_the_values_and_is_finite_in_any_window() {
        for (width, height) in [(0, 0), (1, 1), (1280, 720)] {
            for selected in SettingsRow::ALL {
                let rects = settings_menu(width, height, &settings_view(selected));
                assert!(
                    rects
                        .iter()
                        .all(|r| [r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite()))
                );
            }
        }
        assert!(SETTINGS_TITLE.is_ascii() && BACK_LABEL.is_ascii());
    }

    #[test]
    fn the_settings_buttons_are_stacked_below_the_sliders() {
        let layout = settings_layout(1280, 720);
        let shader = layout.rows[SettingsRow::ShaderPacks.index()];
        let back = layout.rows[SettingsRow::Back.index()];
        assert_eq!(back.y, shader.y + MENU_BUTTON_HEIGHT + MENU_BUTTON_GAP);
        assert!(text_width(SHADER_PACKS_LABEL, MENU_LABEL_SCALE) < MENU_BUTTON_WIDTH);
        let rects = settings_menu(1280, 720, &settings_view(SettingsRow::ShaderPacks));
        assert_eq!(
            fill_of(&rects, &shader).map(|r| r.color),
            Some(MENU_BUTTON_SELECTED_COLOR)
        );
        assert_eq!(
            fill_of(&rects, &back).map(|r| r.color),
            Some(MENU_BUTTON_COLOR)
        );
    }

    fn pack_view(notes: Vec<String>) -> PackView {
        PackView {
            rows: vec![
                "Shader pack: test".to_owned(),
                "Effect sky: on".to_owned(),
                "Back".to_owned(),
            ],
            selected: 1,
            notes,
        }
    }

    #[test]
    fn the_pack_rows_are_stacked_found_by_the_mouse_and_the_selected_one_is_lit() {
        let view = pack_view(Vec::new());
        let rows = pack_layout(1280, 720, &view);
        assert_eq!(rows.len(), 3);
        for pair in rows.windows(2) {
            assert_eq!(pair[1].y, pair[0].y + PACK_ROW_HEIGHT + PACK_ROW_GAP);
        }
        for (index, hit_box) in rows.iter().enumerate() {
            assert_eq!(
                pack_row_at(&rows, hit_box.x + 1.0, hit_box.y + 1.0),
                Some(index)
            );
        }
        assert_eq!(pack_row_at(&rows, 0.0, 0.0), None);
        let rects = pack_menu(1280, 720, &view);
        assert_eq!(
            fill_of(&rects, &rows[1]).map(|r| r.color),
            Some(MENU_BUTTON_SELECTED_COLOR)
        );
        assert_eq!(
            fill_of(&rects, &rows[0]).map(|r| r.color),
            Some(MENU_BUTTON_COLOR)
        );
    }

    #[test]
    fn notes_show_their_first_line_cut_to_the_window_in_their_colour() {
        let long = format!("effect `x` skipped: {}\nsecond line", "y".repeat(500));
        let lines = note_lines(&[long, "short".to_owned()], 640);
        assert_eq!(lines.len(), 2);
        let fits =
            ((640.0 - 2.0 * PANEL_MARGIN) / (GLYPH_PIXELS as f32 * PACK_TEXT_SCALE)) as usize;
        assert_eq!(lines[0].chars().count(), fits);
        assert!(lines[0].ends_with(ELLIPSIS) && !lines[0].contains("second"));
        assert_eq!(lines[1], "short");
        let many = vec!["n".to_owned(); MAX_NOTE_LINES + 3];
        assert_eq!(note_lines(&many, 1280).len(), MAX_NOTE_LINES);
        let rects = pack_menu(1280, 720, &pack_view(vec!["warning".to_owned()]));
        assert!(rects.iter().any(|r| r.color == NOTE_COLOR));
        assert!(
            !pack_menu(1280, 720, &pack_view(Vec::new()))
                .iter()
                .any(|r| r.color == NOTE_COLOR)
        );
    }

    #[test]
    fn the_pack_page_is_finite_in_any_window() {
        for (width, height) in [(0, 0), (1, 1), (1280, 720)] {
            let view = pack_view(vec!["a note".to_owned()]);
            for r in pack_menu(width, height, &view) {
                assert!([r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite()));
            }
        }
        assert!(PACK_TITLE.is_ascii() && SHADER_PACKS_LABEL.is_ascii());
    }

    #[test]
    fn every_line_is_plain_ascii_the_font_can_draw() {
        let text = lines(
            Some(&summary()),
            &RenderStats::default(),
            &StreamStats::default(),
            false,
        )
        .join("\n");
        assert!(text.is_ascii(), "{text}");
    }
}
