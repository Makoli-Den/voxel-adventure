//! Who gets the player's input: the game or the pause menu.
//!
//! The mouse is captured while the player plays, and released while the menu is open. This
//! module is the state machine for that, kept apart from every winit call so each rule is a
//! unit test: the window code only feeds it events (Esc, focus gained or lost, a menu button)
//! and reads back what to do with the cursor and the input.
//!
//! The rules:
//! - Esc opens the menu while playing and closes it again.
//! - Losing the window focus opens the menu. Gaining it again does not close it: the player
//!   resumes on purpose, so the click that focused the window never breaks a block.
//! - A window opened with `--background` starts [`Mode::AwaitingFocus`]: no menu and no
//!   capture until the window is focused for the first time, so scripted checks that never
//!   focus the window behave exactly as before.

use crate::cli::Options;

/// What the input currently does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Started in the background and never focused yet: the game runs, the cursor is left
    /// alone and no menu is shown.
    AwaitingFocus,
    /// The game has the input: the cursor is hidden and captured and the mouse turns the camera.
    Playing,
    /// The menu is open: the cursor is free and the game ignores its input.
    Paused,
}

/// A button of the pause menu, in the order it is drawn from top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuButton {
    /// Closes the menu and goes back to the game.
    Resume,
    /// Opens the settings page.
    Settings,
    /// Ends the game.
    Quit,
}

impl MenuButton {
    /// Every button, top to bottom.
    pub const ALL: [MenuButton; 3] = [MenuButton::Resume, MenuButton::Settings, MenuButton::Quit];

    /// The position of the button in [`MenuButton::ALL`].
    fn index(self) -> usize {
        match self {
            MenuButton::Resume => 0,
            MenuButton::Settings => 1,
            MenuButton::Quit => 2,
        }
    }
}

/// Which page of the open menu is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    /// The buttons: resume, settings, quit.
    Main,
    /// The sliders, the shader pack button and the back button.
    Settings,
    /// The shader pack page: a row per choice, the back button last.
    ShaderPack,
}

/// A row of the settings page, in the order it is drawn from top to bottom: the sliders first,
/// then the buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsRow {
    /// The slider of the horizon (how far the terrain reaches).
    DrawDistance,
    /// The slider of the full-detail radius.
    DetailDistance,
    /// Opens the shader pack page.
    ShaderPacks,
    /// Goes back to the main page.
    Back,
}

impl SettingsRow {
    /// Every row, top to bottom.
    pub const ALL: [SettingsRow; 4] = [
        SettingsRow::DrawDistance,
        SettingsRow::DetailDistance,
        SettingsRow::ShaderPacks,
        SettingsRow::Back,
    ];
    /// How many rows are sliders; they come first in [`SettingsRow::ALL`].
    pub const SLIDER_COUNT: usize = 2;

    /// The position of the row in [`SettingsRow::ALL`].
    pub fn index(self) -> usize {
        match self {
            SettingsRow::DrawDistance => 0,
            SettingsRow::DetailDistance => 1,
            SettingsRow::ShaderPacks => 2,
            SettingsRow::Back => 3,
        }
    }

    /// Whether the row is a slider.
    pub fn is_slider(self) -> bool {
        self.index() < Self::SLIDER_COUNT
    }
}

/// What the window code has to do after a button was used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing more than what the mode change implies.
    Continue,
    /// End the game.
    Quit,
}

/// Whether a run starts in [`Mode::AwaitingFocus`]: a `--background` window may never be
/// focused, and a `--fly` run is a measurement nobody sits at, so neither captures the cursor,
/// shows a menu or pauses its autopilot.
pub fn starts_awaiting(options: &Options) -> bool {
    options.background || options.fly_seconds.is_some()
}

/// Whether a click on the menu may activate a button. The click that gave the window its focus
/// (`just_focused`) must not: it was meant to focus, not to choose.
pub fn click_activates(just_focused: bool) -> bool {
    !just_focused
}

/// What the window code has to do when the mode changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Effects {
    /// Forget held keys and pending requests: their releases now go to the menu.
    pub release_controls: bool,
    /// Capture or free the cursor to match the new mode.
    pub apply_cursor: bool,
}

/// The side effects of going from mode `before` to mode `after`.
pub fn effects(before: Mode, after: Mode) -> Effects {
    Effects {
        release_controls: before != Mode::Paused && after == Mode::Paused,
        apply_cursor: before != after,
    }
}

/// The index one place after (`forward`) or before `index` in a list of `len`, wrapping around.
fn wrapped_step(index: usize, len: usize, forward: bool) -> usize {
    if forward {
        (index + 1) % len
    } else {
        (index + len - 1) % len
    }
}

/// The input mode and the menu's selected button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputMode {
    mode: Mode,
    /// The button Enter would activate; only meaningful while paused on the main page.
    selected: MenuButton,
    /// The page of the open menu; [`Page::Main`] whenever the menu is not open.
    page: Page,
    /// The settings row that is selected; only meaningful on the settings page.
    row: SettingsRow,
    /// The selected row of the shader pack page; only meaningful on that page.
    pack_row: usize,
    /// How many rows the shader pack page has, its back button last; at least 1.
    pack_rows: usize,
}

impl InputMode {
    /// The mode at startup: playing, or waiting for the first focus when the window was
    /// opened in the background.
    pub fn new(background: bool) -> Self {
        Self {
            mode: if background {
                Mode::AwaitingFocus
            } else {
                Mode::Playing
            },
            selected: MenuButton::Resume,
            page: Page::Main,
            row: SettingsRow::DrawDistance,
            pack_row: 0,
            pack_rows: 1,
        }
    }

    /// The selected row of the shader pack page.
    pub fn pack_row(&self) -> usize {
        self.pack_row
    }

    /// Tells how many rows the shader pack page has now (the active pack changed); the
    /// selection stays in range.
    pub fn set_pack_rows(&mut self, rows: usize) {
        self.pack_rows = rows.max(1);
        self.pack_row = self.pack_row.min(self.pack_rows - 1);
    }

    /// The page of the open menu.
    pub fn page(&self) -> Page {
        self.page
    }

    /// The selected settings row.
    pub fn row(&self) -> SettingsRow {
        self.row
    }

    /// The current mode.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Whether the cursor must be hidden and captured, and the mouse turns the camera.
    pub fn is_playing(&self) -> bool {
        self.mode == Mode::Playing
    }

    /// Whether the menu is open: it is drawn and gets the input, and the game stands still.
    pub fn is_paused(&self) -> bool {
        self.mode == Mode::Paused
    }

    /// The button Enter would activate.
    pub fn selected(&self) -> MenuButton {
        self.selected
    }

    /// Opens the menu with the first button selected.
    fn open_menu(&mut self) {
        self.mode = Mode::Paused;
        self.page = Page::Main;
        self.selected = MenuButton::Resume;
    }

    /// The Escape key was pressed: opens the menu, goes back from the settings page, or closes
    /// the menu.
    pub fn escape(&mut self) {
        match (self.mode, self.page) {
            (Mode::Playing, _) => self.open_menu(),
            (Mode::Paused, Page::Settings) => self.page = Page::Main,
            (Mode::Paused, Page::ShaderPack) => self.page = Page::Settings,
            (Mode::Paused, Page::Main) => self.mode = Mode::Playing,
            // No focus yet, so no key can have come from the player.
            (Mode::AwaitingFocus, _) => {}
        }
    }

    /// The window gained focus. Ends the wait of a background window; an open menu stays open.
    pub fn focus_gained(&mut self) {
        if self.mode == Mode::AwaitingFocus {
            self.mode = Mode::Playing;
        }
    }

    /// The window lost focus: opens the menu, so the cursor is released and nothing happens
    /// behind the player's back. A background window that was never focused stays as it is.
    pub fn focus_lost(&mut self) {
        if self.mode == Mode::Playing {
            self.open_menu();
        }
    }

    /// Selects the button above the selected one, wrapping to the last. Only while paused.
    pub fn select_previous(&mut self) {
        self.step_selection(false);
    }

    /// Selects the button below the selected one, wrapping to the first. Only while paused.
    pub fn select_next(&mut self) {
        self.step_selection(true);
    }

    /// Moves the selection of the page one place, wrapping around.
    fn step_selection(&mut self, forward: bool) {
        if !self.is_paused() {
            return;
        }
        match self.page {
            Page::Main => {
                let next = wrapped_step(self.selected.index(), MenuButton::ALL.len(), forward);
                self.selected = MenuButton::ALL[next];
            }
            Page::Settings => {
                let next = wrapped_step(self.row.index(), SettingsRow::ALL.len(), forward);
                self.row = SettingsRow::ALL[next];
            }
            Page::ShaderPack => {
                self.pack_row = wrapped_step(self.pack_row, self.pack_rows, forward);
            }
        }
    }

    /// Selects `button`, for example because the mouse is over it. Only on the main page.
    pub fn select(&mut self, button: MenuButton) {
        if self.is_paused() && self.page == Page::Main {
            self.selected = button;
        }
    }

    /// Selects a settings row, for example because the mouse is over it. Only on the settings
    /// page.
    pub fn select_row(&mut self, row: SettingsRow) {
        if self.is_paused() && self.page == Page::Settings {
            self.row = row;
        }
    }

    /// Selects a row of the shader pack page, for example because the mouse is over it. Only on
    /// that page and only an existing row.
    pub fn select_pack_row(&mut self, row: usize) {
        if self.is_paused() && self.page == Page::ShaderPack && row < self.pack_rows {
            self.pack_row = row;
        }
    }

    /// Uses a row of the shader pack page: the last one (back) returns to the settings page;
    /// the others do nothing here (the window code changes their value).
    pub fn activate_pack_row(&mut self, row: usize) {
        if self.is_paused() && self.page == Page::ShaderPack && self.is_pack_back(row) {
            self.page = Page::Settings;
        }
    }

    /// Whether `row` is the back button of the shader pack page.
    pub fn is_pack_back(&self, row: usize) -> bool {
        row + 1 == self.pack_rows
    }

    /// Uses `button`. Only on the main page while paused; at any other time nothing happens.
    pub fn activate(&mut self, button: MenuButton) -> Outcome {
        if !self.is_paused() || self.page != Page::Main {
            return Outcome::Continue;
        }
        match button {
            MenuButton::Resume => {
                self.mode = Mode::Playing;
                Outcome::Continue
            }
            MenuButton::Settings => {
                self.page = Page::Settings;
                self.row = SettingsRow::DrawDistance;
                Outcome::Continue
            }
            MenuButton::Quit => Outcome::Quit,
        }
    }

    /// Uses a settings row: the back button returns to the main page, the shader pack button
    /// opens its page on the first row, a slider does nothing here (the window code moves it).
    pub fn activate_row(&mut self, row: SettingsRow) {
        if !self.is_paused() || self.page != Page::Settings {
            return;
        }
        match row {
            SettingsRow::Back => self.page = Page::Main,
            SettingsRow::ShaderPacks => {
                self.page = Page::ShaderPack;
                self.pack_row = 0;
            }
            SettingsRow::DrawDistance | SettingsRow::DetailDistance => {}
        }
    }

    /// Uses the selected button or row (the Enter key).
    pub fn activate_selected(&mut self) -> Outcome {
        match self.page {
            Page::Main => self.activate(self.selected),
            Page::Settings => {
                self.activate_row(self.row);
                Outcome::Continue
            }
            Page::ShaderPack => {
                self.activate_pack_row(self.pack_row);
                Outcome::Continue
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paused() -> InputMode {
        let mut input = InputMode::new(false);
        input.escape();
        input
    }

    #[test]
    fn a_normal_start_plays() {
        let input = InputMode::new(false);
        assert_eq!(input.mode(), Mode::Playing);
        assert!(input.is_playing() && !input.is_paused());
    }

    #[test]
    fn a_background_start_waits_without_menu_or_capture() {
        let input = InputMode::new(true);
        assert_eq!(input.mode(), Mode::AwaitingFocus);
        assert!(!input.is_playing() && !input.is_paused());
    }

    #[test]
    fn escape_opens_and_closes_the_menu() {
        let mut input = InputMode::new(false);
        input.escape();
        assert_eq!(input.mode(), Mode::Paused);
        input.escape();
        assert_eq!(input.mode(), Mode::Playing);
    }

    #[test]
    fn escape_does_nothing_before_the_first_focus() {
        let mut input = InputMode::new(true);
        input.escape();
        assert_eq!(input.mode(), Mode::AwaitingFocus);
    }

    #[test]
    fn the_first_focus_starts_the_game_of_a_background_window() {
        let mut input = InputMode::new(true);
        input.focus_gained();
        assert_eq!(input.mode(), Mode::Playing);
    }

    #[test]
    fn losing_focus_before_the_first_focus_changes_nothing() {
        let mut input = InputMode::new(true);
        input.focus_lost();
        assert_eq!(input.mode(), Mode::AwaitingFocus);
    }

    #[test]
    fn losing_focus_opens_the_menu() {
        let mut input = InputMode::new(false);
        input.focus_lost();
        assert!(input.is_paused());
    }

    #[test]
    fn gaining_focus_does_not_close_the_menu() {
        let mut input = InputMode::new(false);
        input.focus_lost();
        input.focus_gained();
        assert!(input.is_paused());
    }

    #[test]
    fn gaining_focus_while_playing_changes_nothing() {
        let mut input = InputMode::new(false);
        input.focus_gained();
        assert_eq!(input.mode(), Mode::Playing);
    }

    #[test]
    fn losing_focus_while_paused_keeps_the_selection() {
        let mut input = paused();
        input.select_next();
        input.focus_lost();
        assert_eq!(input.selected(), MenuButton::Settings);
    }

    #[test]
    fn the_menu_opens_with_resume_selected() {
        let mut input = paused();
        input.select_next();
        input.escape();
        input.escape();
        assert_eq!(input.selected(), MenuButton::Resume);
    }

    #[test]
    fn selection_wraps_in_both_directions() {
        let mut input = paused();
        for expected in [MenuButton::Settings, MenuButton::Quit, MenuButton::Resume] {
            input.select_next();
            assert_eq!(input.selected(), expected);
        }
        for expected in [MenuButton::Quit, MenuButton::Settings, MenuButton::Resume] {
            input.select_previous();
            assert_eq!(input.selected(), expected);
        }
    }

    fn settings_page() -> InputMode {
        let mut input = paused();
        input.select(MenuButton::Settings);
        assert_eq!(input.activate_selected(), Outcome::Continue);
        input
    }

    #[test]
    fn the_settings_button_opens_the_settings_page_and_stays_paused() {
        let input = settings_page();
        assert_eq!(input.page(), Page::Settings);
        assert!(input.is_paused());
        assert_eq!(input.row(), SettingsRow::DrawDistance);
    }

    #[test]
    fn escape_goes_back_from_settings_before_it_closes_the_menu() {
        let mut input = settings_page();
        input.escape();
        assert_eq!((input.page(), input.mode()), (Page::Main, Mode::Paused));
        input.escape();
        assert_eq!(input.mode(), Mode::Playing);
    }

    #[test]
    fn rows_wrap_in_both_directions_and_the_back_row_returns() {
        let mut input = settings_page();
        input.select_previous();
        assert_eq!(input.row(), SettingsRow::Back);
        input.select_next();
        assert_eq!(input.row(), SettingsRow::DrawDistance);
        input.select_row(SettingsRow::Back);
        assert_eq!(input.activate_selected(), Outcome::Continue);
        assert_eq!(input.page(), Page::Main);
    }

    #[test]
    fn a_slider_row_is_not_activated_and_buttons_are_not_used_on_the_settings_page() {
        let mut input = settings_page();
        input.activate_row(SettingsRow::DetailDistance);
        assert_eq!(input.page(), Page::Settings);
        assert_eq!(input.activate(MenuButton::Quit), Outcome::Continue);
        assert!(
            SettingsRow::ALL[..SettingsRow::SLIDER_COUNT]
                .iter()
                .all(|row| row.is_slider())
        );
        assert!(!SettingsRow::Back.is_slider());
    }

    fn pack_page(rows: usize) -> InputMode {
        let mut input = settings_page();
        input.set_pack_rows(rows);
        input.select_row(SettingsRow::ShaderPacks);
        input.activate_selected();
        input
    }

    #[test]
    fn the_shader_pack_button_opens_its_page_and_escape_returns_to_settings() {
        let mut input = pack_page(3);
        assert_eq!(input.page(), Page::ShaderPack);
        assert_eq!(input.pack_row(), 0);
        input.escape();
        assert_eq!(input.page(), Page::Settings);
    }

    #[test]
    fn pack_rows_wrap_and_only_the_last_one_goes_back() {
        let mut input = pack_page(3);
        input.select_previous();
        assert_eq!(input.pack_row(), 2);
        assert!(input.is_pack_back(2) && !input.is_pack_back(1));
        input.select_next();
        assert_eq!(input.pack_row(), 0);
        input.activate_pack_row(1);
        assert_eq!(input.page(), Page::ShaderPack);
        input.select_pack_row(7);
        assert_eq!(input.pack_row(), 0, "no such row");
        input.select_pack_row(2);
        input.activate_selected();
        assert_eq!(input.page(), Page::Settings);
    }

    #[test]
    fn fewer_pack_rows_keep_the_selection_in_range() {
        let mut input = pack_page(5);
        input.select_pack_row(4);
        input.set_pack_rows(2);
        assert_eq!(input.pack_row(), 1);
        input.set_pack_rows(0);
        assert_eq!(input.pack_row(), 0);
        assert!(input.is_pack_back(0));
    }

    #[test]
    fn reopening_the_menu_starts_on_the_main_page() {
        let mut input = settings_page();
        input.focus_lost();
        input.escape();
        input.escape();
        input.escape();
        assert_eq!((input.page(), input.mode()), (Page::Main, Mode::Paused));
    }

    #[test]
    fn selection_changes_only_while_paused() {
        let mut input = InputMode::new(false);
        input.select_next();
        input.select(MenuButton::Quit);
        assert_eq!(input.selected(), MenuButton::Resume);
    }

    #[test]
    fn the_mouse_can_select_a_button() {
        let mut input = paused();
        input.select(MenuButton::Quit);
        assert_eq!(input.selected(), MenuButton::Quit);
    }

    #[test]
    fn resume_closes_the_menu() {
        let mut input = paused();
        assert_eq!(input.activate_selected(), Outcome::Continue);
        assert_eq!(input.mode(), Mode::Playing);
    }

    #[test]
    fn quit_asks_to_end_the_game() {
        let mut input = paused();
        input.select_previous();
        assert_eq!(input.activate_selected(), Outcome::Quit);
        assert_eq!(input.activate(MenuButton::Quit), Outcome::Quit);
    }

    #[test]
    fn buttons_do_nothing_while_the_menu_is_closed() {
        for background in [false, true] {
            let mut input = InputMode::new(background);
            let before = input.mode();
            assert_eq!(input.activate(MenuButton::Quit), Outcome::Continue);
            assert_eq!(input.activate_selected(), Outcome::Continue);
            assert_eq!(input.mode(), before);
        }
    }

    fn options(background: bool, fly: Option<f32>) -> Options {
        Options {
            background,
            fly_seconds: fly,
            ..Options::default()
        }
    }

    #[test]
    fn scripted_runs_start_awaiting_focus() {
        assert!(!starts_awaiting(&options(false, None)));
        assert!(starts_awaiting(&options(true, None)));
        assert!(starts_awaiting(&options(false, Some(5.0))));
        assert!(starts_awaiting(&options(true, Some(5.0))));
    }

    #[test]
    fn the_focusing_click_does_not_activate() {
        assert!(!click_activates(true));
        assert!(click_activates(false));
    }

    #[test]
    fn opening_the_menu_releases_the_controls_and_the_cursor() {
        let e = effects(Mode::Playing, Mode::Paused);
        assert!(e.release_controls && e.apply_cursor);
    }

    #[test]
    fn resuming_captures_without_releasing_the_controls() {
        let e = effects(Mode::Paused, Mode::Playing);
        assert!(!e.release_controls && e.apply_cursor);
    }

    #[test]
    fn the_first_focus_captures() {
        let e = effects(Mode::AwaitingFocus, Mode::Playing);
        assert!(!e.release_controls && e.apply_cursor);
    }

    #[test]
    fn no_change_has_no_effects() {
        for mode in [Mode::AwaitingFocus, Mode::Playing, Mode::Paused] {
            let e = effects(mode, mode);
            assert!(!e.release_controls && !e.apply_cursor, "{mode:?}");
        }
    }

    #[test]
    fn every_button_has_its_own_index() {
        for (position, button) in MenuButton::ALL.into_iter().enumerate() {
            assert_eq!(button.index(), position);
        }
    }
}
