//! Game entry point.
//!
//! This is where the layers are wired together: it stacks the resource packs, opens the
//! window, creates the renderer with the shaders from the packs, starts the mods' scripts,
//! streams terrain chunks in around the camera and runs the event loop, flying a camera over
//! the terrain and sending the player's block edits to the mods. Networking will join later.
//!
//! The mouse is captured while the player plays; Esc, losing the window focus or the menu's
//! buttons switch the input mode (the rules live in `input_mode`, this file only applies them
//! to the window).

mod camera;
mod cli;
mod content;
mod controls;
mod day_cycle;
mod editing;
mod hud;
mod input_mode;
mod metrics;
mod mod_scripts;
mod pacing;
mod packs;
mod physics;
mod route;
mod selection;
mod settings;
mod shader_pack;
mod startup;
mod streaming;
mod view_distance;

use std::any::Any;
use std::collections::HashSet;
use std::env;
use std::error::Error;
use std::fmt::Display;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use glam::Vec3;
use vox_content::BlockTextures;
use vox_mods::{DiscoveredMod, ModHost, ModStatus};
use vox_render::{
    CameraView, DepthMode, Fog, RenderError, RenderStats, Renderer, ShaderSources, SkippedEffect,
    TextureLayers, create_renderer,
};
use vox_world::{BlockId, BlockRegistry, ChunkMesh, ChunkQuad, TilePos, World, raycast_with};
use winit::application::ApplicationHandler;
use winit::event::{
    DeviceEvent, DeviceId, ElementState, MouseButton, MouseScrollDelta, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{CursorGrabMode, Window, WindowId};

use camera::{Camera, Movement};
use cli::{Command, Options};
use content::Content;
use controls::Controls;
use day_cycle::DayClock;
use editing::{Edit, EditAction, EditedChunks, REACH};
use input_mode::{InputMode, MenuButton, Outcome, Page, SettingsRow};
use metrics::FrameHistory;
use pacing::MAX_FRAME_TIME;
use packs::{InstalledPack, ShaderPacks};
use physics::{Body, Space, WalkInput};
use route::Route;
use selection::Selection;
use settings::{Settings, Slider};
use shader_pack::PackSettings;
use streaming::{ChunkStreamer, ColumnSpans, StreamStats, Terrain, area, remesh};

/// The window title.
const WINDOW_TITLE: &str = "Voxel Adventure";
/// The exit code for a mistake on the command line.
const EXIT_USAGE: u8 = 2;
/// Seed of the terrain that is generated at startup.
const WORLD_SEED: u32 = 1;
/// How far above the spawn point's ground the camera starts, in blocks: high enough to see the
/// land around it (and the trees, up to 9 blocks tall), low enough to stay among the hills.
const CAMERA_START_HEIGHT: f32 = 30.0;
/// How far behind the spawn point (towards +Z) the camera starts, in blocks, so it looks at
/// the land in front of the spawn from a little way back.
const CAMERA_START_BACK: f32 = 30.0;

/// Where the camera starts: above the land at the spawn point of `seed` (decision 0017), so the
/// player always begins over land, whatever the seed.
fn camera_start(seed: u32) -> Vec3 {
    let [x, y, z] = vox_world::spawn_point(seed);
    Vec3::new(
        x as f32 + 0.5,
        y as f32 + CAMERA_START_HEIGHT,
        z as f32 + 0.5 + CAMERA_START_BACK,
    )
}
/// The camera's start yaw in radians; 0 looks along -Z, towards the loaded area.
const CAMERA_START_YAW: f32 = 0.0;
/// The camera's start pitch in radians; negative looks down at the terrain.
const CAMERA_START_PITCH: f32 = -0.35;
/// How fast the camera flies, in blocks per second. The loaded area is hundreds of blocks
/// across, so this is brisk.
const MOVE_SPEED: f32 = 40.0;
/// How far the camera turns per pixel of mouse motion, in radians.
const LOOK_SENSITIVITY: f32 = 0.0025;

/// Hands meshes to the renderer as packed quads (decision 0018).
#[derive(Debug, Default)]
struct MeshUploader {
    /// Reused for the packed quads of every mesh.
    quads: Vec<ChunkQuad>,
    /// Whether a full mesh pool has been reported; it is reported once per run.
    pool_full_reported: bool,
}

impl MeshUploader {
    /// Hands `mesh` to the renderer as the mesh of `tile`. An empty mesh removes the tile's
    /// entry. A full mesh pool is not fatal: the tile keeps its previous mesh (or stays
    /// without one), see [`Self::tolerate_full_pool`].
    fn upload(
        &mut self,
        renderer: &mut Box<dyn Renderer>,
        tile: TilePos,
        mesh: &ChunkMesh,
    ) -> Result<(), RenderError> {
        self.quads.clear();
        mesh.pack_quads_into(&mut self.quads);
        // The water quads follow the opaque ones in the same slice (decision 0020).
        self.quads.extend_from_slice(&mesh.water);
        let water_quads = mesh.water.len() as u32;
        let result = renderer.set_tile_mesh(tile, &self.quads, mesh.face_quads, water_quads);
        self.tolerate_full_pool(result)
    }

    /// Turns `RenderError::OutOfMeshMemory` into success, printing it to stderr the first time:
    /// a missing piece of terrain is better than ending the game. Other errors pass through.
    fn tolerate_full_pool(&mut self, result: Result<(), RenderError>) -> Result<(), RenderError> {
        match result {
            Err(RenderError::OutOfMeshMemory) => {
                if !std::mem::replace(&mut self.pool_full_reported, true) {
                    eprintln!(
                        "warning: {}; meshes that do not fit are skipped",
                        RenderError::OutOfMeshMemory
                    );
                }
                Ok(())
            }
            other => other,
        }
    }
}

/// Bytes in a mebibyte, for the memory figures of the log lines.
const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;

/// Timing of the first fill of the area and the horizon around the camera, for one log line:
/// the time from the start until nothing is queued any more, and the time spent in uploads on
/// the way. After that, how often columns or tiles were still waiting, the cheap stand-in for
/// holes in the ground until step S8 measures the uncovered area.
struct FillReport {
    /// When streaming started.
    started: Instant,
    /// Time spent in `set_tile_mesh` so far.
    upload_time: Duration,
    /// Meshes uploaded so far.
    uploads: u32,
    /// Whether the line has been printed; it is printed once.
    printed: bool,
    /// Frames since the first fill.
    frames_after_fill: u32,
    /// Of those, frames with columns or tiles waiting (a hole, or new ground at the edge).
    frames_waiting: u32,
    /// The most columns and tiles waiting in one frame after the first fill.
    most_waiting: usize,
}

impl FillReport {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            upload_time: Duration::ZERO,
            uploads: 0,
            printed: false,
            frames_after_fill: 0,
            frames_waiting: 0,
            most_waiting: 0,
        }
    }

    /// Counts a frame after the first fill and whether columns or tiles were waiting in it.
    fn add_frame(&mut self, stats: &StreamStats) {
        if !self.printed {
            return;
        }
        self.frames_after_fill = self.frames_after_fill.saturating_add(1);
        let waiting = stats.waiting();
        if waiting > 0 {
            self.frames_waiting = self.frames_waiting.saturating_add(1);
        }
        self.most_waiting = self.most_waiting.max(waiting);
    }

    /// The figures since the first fill, for the run summary.
    fn waiting_summary(&self) -> String {
        if !self.printed {
            return "first fill not reached".to_owned();
        }
        format!(
            "after the first fill {} of {} frames had columns or tiles waiting (most {})",
            self.frames_waiting, self.frames_after_fill, self.most_waiting
        )
    }

    /// Adds a frame's uploads.
    fn add_uploads(&mut self, count: usize, took: Duration) {
        self.uploads = self
            .uploads
            .saturating_add(u32::try_from(count).unwrap_or(u32::MAX));
        self.upload_time += took;
    }

    /// The log line, the first time it is asked for after the queue emptied.
    fn line_once(&mut self, streamer: &ChunkStreamer) -> Option<String> {
        let stats = streamer.stats();
        if self.printed || stats.waiting() > 0 {
            return None;
        }
        self.printed = true;
        let average_job = streamer.average_job_time().unwrap_or_default();
        let average_tile = streamer.average_tile_time().unwrap_or_default();
        let average_upload = if self.uploads > 0 {
            self.upload_time / self.uploads
        } else {
            Duration::ZERO
        };
        Some(format!(
            "Streaming: {} columns and {} tiles loaded in {:.1} ms ({} meshes, {:.1} MiB), average job {:.3} ms column / {:.3} ms tile, average upload {:.3} ms, {} workers",
            stats.loaded,
            stats.tiles_loaded,
            metrics::millis(self.started.elapsed()),
            self.uploads,
            stats.mesh_bytes as f64 / BYTES_PER_MIB,
            metrics::millis(average_job),
            metrics::millis(average_tile),
            metrics::millis(average_upload),
            streamer.worker_count()
        ))
    }
}

/// Application state driven by the window event loop.
struct App {
    options: Options,
    /// The view distances the player set (the file's, over which the command line won); the
    /// settings page moves them.
    settings: Settings,
    /// What the settings file holds: the file's values, with only the sliders the player moved
    /// replaced, so a value given on the command line is never written to the file.
    stored: Settings,
    /// Where `stored` is written.
    settings_path: PathBuf,
    /// Whether `stored` changed since it was last written.
    settings_dirty: bool,
    /// The slider the left button holds while it is down on the settings page.
    dragging: Option<SettingsRow>,
    /// The shader pack choices the game runs with: the file's, with a `--pack` shader pack as
    /// the chosen pack for the session; the shader pack page changes them.
    pack_settings: PackSettings,
    /// The shader pack choices the file holds: the file's, with only what the player changed
    /// on the page replaced, so a `--pack` shader pack is never saved.
    stored_pack: PackSettings,
    /// The shader packs the player can choose and the ones that were refused.
    shader_packs: ShaderPacks,
    /// The effects of the active pack that do not run, with the reason (the page marks them).
    skipped_effects: Vec<SkippedEffect>,
    /// The warnings the shader pack page shows: refused packs, a pack that cannot run, the
    /// skipped effects.
    pack_notes: Vec<String>,
    /// Every warning already printed, so applying the pack again does not repeat one.
    printed_notes: HashSet<String>,
    /// The time of day; the renderer gets the sun from it every frame.
    day: DayClock,
    /// The GLSL of every pipeline, read from the packs before the window opens.
    shaders: ShaderSources,
    /// The block textures, read from the packs before the window opens and handed to the
    /// renderer when it is created; `None` after that, so the pixels are not kept twice.
    block_textures: Option<BlockTextures>,
    /// When the app was created, for the `--fly` autopilot's duration.
    run_started: Instant,
    /// The benchmark route of `--route`, which steers the camera; `None` without it.
    route: Option<Route>,
    /// The route's per-second lines, printed when the game ends. Writing to a redirected
    /// standard output blocked the frame for 76-242 ms every few seconds on the development
    /// machine (`docs/benchmarks.md`), which the route then measured as its own stalls.
    route_lines: Vec<String>,
    window: Option<Arc<Window>>,
    renderer: Option<Box<dyn Renderer>>,
    /// The terrain every streaming job and every remesh generates from.
    terrain: Arc<Terrain>,
    /// The blocks the player may place and the one the place key puts down.
    selection: Selection,
    /// Every registered block, so the mods can name the blocks of the world.
    registry: BlockRegistry,
    /// The running mod scripts; the player's block edits are sent to them.
    mods: ModHost,
    /// Loads and unloads the terrain around the camera; set up with the renderer.
    streamer: Option<ChunkStreamer>,
    /// Progress of the first fill, for the log line.
    fill: FillReport,
    /// The chunks that are loaded around the camera: what the player's ray hits and edits.
    /// Chunks are added and dropped as streaming loads and unloads them, so it stays as big
    /// as the view area.
    world: World,
    /// The span of every loaded column: what physics and editing know of the layers that are
    /// not in `world`. Updated together with `world` from the streaming changes.
    spans: ColumnSpans,
    /// The liquid block (water): the body passes through it and the edit ray does not stop at
    /// it, so the player can swim and build under water.
    liquid: BlockId,
    /// The chunks the player wrote into, whose neighbours must be completed when they stream
    /// in again (decision 0015).
    edited: EditedChunks,
    /// Reused for the mesh of every chunk rebuilt after an edit.
    edit_scratch: ChunkMesh,
    /// Packs every mesh handed to the renderer.
    uploader: MeshUploader,
    camera: Camera,
    /// The horizon in blocks the game streams tiles to: the option, lowered for the mesh
    /// budget and the depth buffer when the renderer starts (0: no tiles).
    horizon: i32,
    /// The fog in the air, set from the view radius and the horizon: it ends where the drawn
    /// terrain may end. Under water the renderer gets [`view_distance::eye_fog`] instead.
    fog: Fog,
    /// Distance of the camera's far plane in blocks, just beyond the fog end.
    far_plane: f32,
    /// How the renderer maps depth, so the projection matches it; read from the renderer
    /// when it is created.
    depth_mode: DepthMode,
    /// The player's box. While flying it only follows the camera; while walking it moves the
    /// camera.
    body: Body,
    /// Whether the player walks (collision and gravity) instead of flying; the G key toggles.
    walking: bool,
    controls: Controls,
    /// Whether the game or the pause menu has the input, and the menu's selection.
    input_mode: InputMode,
    /// The last position of the mouse cursor in window pixels, for clicks on the menu.
    cursor: (f32, f32),
    /// Whether the frame rate is capped (twice the monitor's refresh rate, see `pacing`).
    /// Off by default, so the metrics show what the game can really do; the L key toggles it.
    frame_limit: bool,
    /// Whether the metrics panel is shown; the F3 key toggles it.
    hud_visible: bool,
    /// When the previous frame started, to measure how long it took.
    last_frame: Instant,
    /// Time between two frames, derived from the monitor's refresh rate.
    frame_interval: Duration,
    /// When the next frame is due.
    next_frame: Instant,
    /// True while the window has zero size. The loop sleeps instead of spinning.
    minimized: bool,
    /// The last ten seconds of frames, for the live figures in the metrics panel.
    live_frames: FrameHistory,
    /// Every frame of the run (up to a limit), for the summary printed at exit.
    run_frames: FrameHistory,
    /// When the metrics panel was last refreshed.
    last_report: Instant,
    /// What the renderer reported after the latest frame.
    render_stats: RenderStats,
    /// Set when the window was minimized: the first frame after it follows a pause, not a
    /// frame time, so it is not recorded.
    skip_next_sample: bool,
    /// The error that stopped the game, reported after the event loop ends.
    error: Option<String>,
}

impl App {
    fn new(
        options: Options,
        shaders: ShaderSources,
        content: Content,
        mods: ModHost,
        shader_packs: ShaderPacks,
    ) -> Self {
        let input_mode = InputMode::new(input_mode::starts_awaiting(&options));
        // Without tiles until `start` knows what the renderer's depth buffer allows.
        let route = options.route.then(|| {
            Route::new(
                camera_start(WORLD_SEED),
                CAMERA_START_YAW,
                CAMERA_START_PITCH,
            )
        });
        let settings_path = settings::file_path();
        let stored = Settings::load(&settings_path);
        let settings = stored.with_overrides(&options);
        let stored_pack = load_pack_settings(&settings_path);
        let mut pack_settings = stored_pack.clone();
        if let Some(id) = &shader_packs.from_command_line {
            pack_settings.shader_pack = Some(id.clone());
        }
        let fog = view_distance::fog(settings.view_radius, 0);
        Self {
            day: DayClock::new(settings.day_minutes),
            settings,
            stored,
            settings_path,
            settings_dirty: false,
            dragging: None,
            pack_settings,
            stored_pack,
            shader_packs,
            skipped_effects: Vec::new(),
            pack_notes: Vec::new(),
            printed_notes: HashSet::new(),
            terrain: Arc::new(Terrain::new(
                WORLD_SEED,
                content.terrain,
                content.face_textures(),
            )),
            selection: content.selection,
            registry: content.registry,
            mods,
            options,
            shaders,
            block_textures: Some(content.textures),
            run_started: Instant::now(),
            route,
            route_lines: Vec::new(),
            window: None,
            renderer: None,
            streamer: None,
            fill: FillReport::new(),
            world: World::new(),
            spans: ColumnSpans::default(),
            liquid: content.terrain.water,
            edited: EditedChunks::default(),
            edit_scratch: ChunkMesh::default(),
            uploader: MeshUploader::default(),
            camera: Camera::new(
                camera_start(WORLD_SEED),
                CAMERA_START_YAW,
                CAMERA_START_PITCH,
            ),
            horizon: 0,
            fog,
            far_plane: view_distance::far_plane(fog),
            // A placeholder: `start` overwrites it from the renderer before the first
            // `set_camera`, and no projection is built before the renderer exists.
            depth_mode: DepthMode::Standard,
            body: Body::from_eye(camera_start(WORLD_SEED).to_array()),
            walking: false,
            controls: Controls::default(),
            input_mode,
            cursor: (0.0, 0.0),
            frame_limit: false,
            hud_visible: true,
            last_frame: Instant::now(),
            frame_interval: pacing::frame_interval(None),
            next_frame: Instant::now(),
            minimized: false,
            live_frames: FrameHistory::live(),
            run_frames: FrameHistory::whole_run(),
            last_report: Instant::now(),
            render_stats: RenderStats::default(),
            skip_next_sample: false,
            error: None,
        }
    }

    /// Opens the window, creates the renderer and starts streaming the terrain.
    fn start(&mut self, event_loop: &ActiveEventLoop) -> Result<(), Box<dyn Error>> {
        // `--background` opens the window without taking the focus from whatever the
        // player is doing in another window.
        let attributes = Window::default_attributes()
            .with_title(WINDOW_TITLE)
            .with_active(!self.options.background);
        let window = Arc::new(event_loop.create_window(attributes)?);
        let size = window.inner_size();
        let mut renderer =
            create_renderer(Arc::clone(&window), size.width, size.height, &self.shaders)?;
        println!("Rendering on: {}", renderer.device_name());
        if let Some(textures) = self.block_textures.take() {
            renderer
                .set_block_textures(&texture_layers(&textures))
                .map_err(|error| {
                    format!(
                        "cannot use the block textures: {error}; check the packs given with --pack"
                    )
                })?;
        }
        self.depth_mode = renderer.depth_mode();
        let horizon = view_distance::effective_horizon(
            self.settings.horizon,
            self.settings.view_radius,
            self.depth_mode.max_horizon(),
        );
        if let Some(note) =
            view_distance::horizon_note(self.settings.horizon, self.settings.view_radius, horizon)
        {
            eprintln!("{note}");
        }
        self.horizon = horizon.blocks;
        self.fog = view_distance::fog(self.settings.view_radius, self.horizon);
        self.far_plane = view_distance::far_plane(self.fog);
        renderer.set_fog(self.fog);
        renderer.set_camera(&self.camera_view(size.width, size.height));

        // No chunk is loaded here: the first frames stream them in, nearest first.
        self.fill = FillReport::new();
        self.streamer = Some(ChunkStreamer::new(
            Arc::clone(&self.terrain),
            self.settings.view_radius,
            self.horizon,
        ));
        self.window = Some(window);
        self.renderer = Some(renderer);
        self.apply_shader_pack()?;
        println!(
            "Shader pack: {}",
            self.pack_settings
                .shader_pack
                .as_deref()
                .unwrap_or(shader_pack::NO_PACK)
        );
        self.apply_cursor();
        self.update_frame_interval();
        self.refresh_hud()?;
        self.last_frame = Instant::now();
        self.next_frame = self.last_frame;
        self.last_report = self.last_frame;
        Ok(())
    }

    /// Reads the refresh rate of the monitor the window is on and sets the frame interval
    /// from it. Called again when the window moves, since the other monitor may differ.
    fn update_frame_interval(&mut self) {
        let Some(window) = &self.window else {
            return;
        };
        let refresh = window
            .current_monitor()
            .and_then(|monitor| monitor.refresh_rate_millihertz());
        self.frame_interval = pacing::frame_interval(refresh);
    }

    /// Moves the camera for the time since the last frame and hands it to the renderer.
    fn update_camera(&mut self, since_last_frame: Duration) {
        let dt = since_last_frame.as_secs_f32().min(MAX_FRAME_TIME);
        self.day.advance(dt);
        // The autopilots always fly, whatever mode the player toggled.
        if let Some(route) = self.route.as_mut() {
            self.camera = route.camera();
            self.body = Body::from_eye(self.camera.position().to_array());
        } else if self.walking && self.options.fly_seconds.is_none() {
            // Walking: the body decides where the eye is (decision 0012). While the menu is
            // open the body stands still, so the player does not fall (or keep walking)
            // while paused.
            if !self.input_mode.is_paused() {
                let movement = self.controls.movement();
                let input = WalkInput {
                    direction: self.camera.walk_direction(movement),
                    jump: movement.up > 0.0,
                };
                let space = Space {
                    world: &self.world,
                    spans: &self.spans,
                    liquid: self.liquid,
                };
                self.body.step(space, input, dt);
                self.camera.set_position(Vec3::from(self.body.eye()));
            }
        } else {
            let (movement, speed) = if self.options.fly_seconds.is_some() {
                // The autopilot flies sideways, keeping the height, so the camera always meets
                // terrain that has not been streamed in yet.
                let sideways = Movement {
                    right: 1.0,
                    ..Movement::default()
                };
                (sideways, cli::FLY_SPEED)
            } else {
                (self.controls.movement(), MOVE_SPEED)
            };
            self.camera.translate(movement, speed * dt);
            self.camera
                .clamp_height(camera::FLY_FLOOR, camera::FLY_CEILING);
            // The body follows the flying eye, so placing a block still keeps clear of it and
            // switching to walking continues from here.
            self.body = Body::from_eye(self.camera.position().to_array());
        }

        // The aspect ratio comes from the window. For a frame or so after a resize the
        // swapchain may still have the old size, which only stretches that one frame.
        let Some(size) = self.window.as_ref().map(|window| window.inner_size()) else {
            return;
        };
        let view = self.camera_view(size.width, size.height);
        let fog = view_distance::eye_fog(self.fog, &self.world, self.liquid, view.position);
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.set_camera(&view);
            renderer.set_fog(fog);
            renderer.set_sun(self.day.sun());
        }
    }

    /// What the renderer needs of the camera for a window of `width` by `height` pixels:
    /// the matrix around the eye with the far plane just beyond the fog, in the renderer's
    /// depth mode, and the eye.
    fn camera_view(&self, width: u32, height: u32) -> CameraView {
        CameraView {
            view_projection: self.camera.view_projection(
                width,
                height,
                self.far_plane,
                self.depth_mode,
            ),
            position: self.camera.position().to_array(),
        }
    }

    /// One frame of streaming: loads and unloads chunk columns and tiles around the camera and
    /// hands the finished meshes to the renderer. Removals come first, so their memory is freed
    /// before the uploads need it. An unloaded column takes every chunk of it along, also those
    /// an edit created; a streamed chunk never replaces one already in the world, and neither
    /// does its mesh. Tiles of level 1 or more have keys of their own level, so they never
    /// meet a chunk's mesh in the renderer.
    fn stream(&mut self) -> Result<(), Box<dyn Error>> {
        let (Some(streamer), Some(renderer)) = (self.streamer.as_mut(), self.renderer.as_mut())
        else {
            return Ok(());
        };
        let changes = streamer.update(area::chunk_of(self.camera.position().to_array()))?;
        for column in &changes.removed {
            for pos in column.chunks() {
                renderer.remove_tile_mesh(TilePos::chunk(pos));
            }
        }
        for tile in &changes.removed_tiles {
            renderer.remove_tile_mesh(*tile);
        }
        let arrived: Vec<_> = changes.loaded.iter().map(|loaded| loaded.column).collect();
        let kept = editing::apply_streamed(
            &mut self.world,
            &mut self.spans,
            &mut self.edited,
            &changes.removed,
            changes.loaded,
        );
        let uploading = Instant::now();
        let mut uploaded = 0;
        // An upload error is fatal (the caller exits the game), so the streamer's record of
        // what is loaded need not be corrected when one fails halfway. A full mesh pool is the
        // exception: the mesh is skipped (`MeshUploader`) and the streamer counts it as loaded.
        for (pos, mesh) in changes
            .uploads
            .iter()
            .filter(|(pos, _)| !kept.contains(pos))
        {
            self.uploader.upload(renderer, TilePos::chunk(*pos), mesh)?;
            uploaded += 1;
        }
        for (tile, mesh) in &changes.tile_uploads {
            self.uploader.upload(renderer, *tile, mesh)?;
            uploaded += 1;
        }
        if uploaded > 0 {
            self.fill.add_uploads(uploaded, uploading.elapsed());
        }
        // After the uploads, so a remeshed neighbour that arrived in this frame keeps the
        // remeshed version.
        let beside = editing::create_chunks_beside_edits(
            &mut self.world,
            &self.terrain,
            &self.spans,
            &self.edited,
            &arrived,
        );
        for pos in beside {
            if remesh(
                &self.terrain,
                &self.world,
                &self.spans,
                pos,
                &mut self.edit_scratch,
            ) {
                let tile = TilePos::chunk(pos);
                self.uploader.upload(renderer, tile, &self.edit_scratch)?;
            }
        }
        if let Some(line) = self.fill.line_once(streamer) {
            println!("{line}");
        }
        self.fill.add_frame(&streamer.stats());
        Ok(())
    }

    /// Applies the number key and wheel movement since the last frame to the selected block
    /// and shows the new block in the panel.
    fn update_selection(&mut self) -> Result<(), RenderError> {
        let mut changed = false;
        if let Some(slot) = self.controls.take_slot() {
            changed |= self.selection.select_slot(slot);
        }
        let steps = self.controls.take_wheel_steps();
        if steps != 0 {
            changed |= self.selection.cycle(steps);
        }
        if changed {
            self.refresh_hud()?;
        }
        Ok(())
    }

    /// Carries out the edit the player asked for since the last frame, if any: casts a ray
    /// from the eye along the look direction and applies the edit the ray picks.
    ///
    /// The ray is only cast when an edit was asked for, since nothing shows the targeted block.
    fn edit(&mut self) -> Result<(), RenderError> {
        let Some(action) = self.controls.take_edit() else {
            return Ok(());
        };
        let eye = self.camera.position().to_array();
        let direction = self.camera.forward().to_array();
        // Missing chunks above a loaded column's span are air, so a ray from the flying height
        // reaches the terrain (decision 0015).
        let lookup = |block| editing::ray_sees(&self.world, &self.spans, self.liquid, block);
        let Some(hit) = raycast_with(lookup, eye, direction, REACH) else {
            return Ok(());
        };
        let Some(edit) = editing::plan(action, &hit, &self.body, self.selection.selected()) else {
            return Ok(());
        };
        self.apply_edit(action, edit)
    }

    /// Writes the player's `edit` (after creating the chunks under the terrain it needs), sends
    /// the event to the mods, writes what they asked for and rebuilds the mesh of every chunk
    /// the writes made out of date, each once (decisions 0014 and 0015). The mods see the world
    /// after the player's write and cannot undo it. An edit that created chunks logs its cost
    /// (decision 0015 budgets it).
    fn apply_edit(&mut self, action: EditAction, edit: Edit) -> Result<(), RenderError> {
        if self.renderer.is_none() {
            return Ok(());
        }
        let started = Instant::now();
        let Some(done) = editing::player_edit(
            &mut self.world,
            &self.terrain,
            &self.spans,
            &mut self.edited,
            action,
            &edit,
        ) else {
            return Ok(());
        };
        let mut stale = done.stale;
        let mod_edits = self
            .mods
            .block_event(&done.event, &self.world, &self.registry);
        let mod_created = editing::apply_mod_edits(
            &mut self.world,
            &self.terrain,
            &self.spans,
            &mut self.edited,
            &mod_edits,
            &mut stale,
        );
        let Some(renderer) = self.renderer.as_mut() else {
            return Ok(());
        };
        for pos in stale.as_slice() {
            if remesh(
                &self.terrain,
                &self.world,
                &self.spans,
                *pos,
                &mut self.edit_scratch,
            ) {
                // An empty mesh removes the chunk's entry, so a chunk that was dug empty vanishes.
                let tile = TilePos::chunk(*pos);
                self.uploader.upload(renderer, tile, &self.edit_scratch)?;
            }
        }
        let created = done.created + mod_created;
        if created > 0 {
            println!(
                "Edit: {created} chunks created, {} remeshed in {:.3} ms",
                stale.as_slice().len(),
                metrics::millis(started.elapsed())
            );
        }
        Ok(())
    }

    /// Updates the camera, streams chunks, draws one frame and records how long it all took.
    ///
    /// The recorded work time covers moving the camera, streaming and the renderer's
    /// `render_frame` (which includes waiting for the GPU), but not refreshing the metrics
    /// panel; that cost shows up in the next frame's interval.
    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        let started = Instant::now();
        let interval = started.duration_since(self.last_frame);
        self.last_frame = started;

        self.update_camera(interval);
        if let Some(seconds) = self.options.fly_seconds {
            if self.run_started.elapsed().as_secs_f32() >= seconds {
                event_loop.exit();
                return;
            }
        }
        if let Err(error) = self.stream() {
            self.fail(event_loop, error);
            return;
        }
        // Before the edit, so a block chosen and placed in the same frame is the chosen one.
        if let Err(error) = self.update_selection() {
            self.fail(event_loop, error);
            return;
        }
        // After streaming, so the world holds the chunks that were just loaded.
        if let Err(error) = self.edit() {
            self.fail(event_loop, error);
            return;
        }
        print_mod_messages(&mut self.mods);
        let result = self
            .renderer
            .as_mut()
            .map(|renderer| renderer.render_frame());
        if let Some(Err(error)) = result {
            self.fail(event_loop, error);
            return;
        }
        if let Some(renderer) = &self.renderer {
            self.render_stats = renderer.stats();
        }
        if let Err(error) = self.record_frame(interval, started.elapsed()) {
            self.fail(event_loop, error);
        }
        // After recording, so the frame that ends the route completes its last second.
        if self.route.as_ref().is_some_and(Route::finished) {
            event_loop.exit();
        }
    }

    /// Adds a finished frame to the metrics and refreshes the metrics panel now and then.
    fn record_frame(&mut self, interval: Duration, work: Duration) -> Result<(), RenderError> {
        if self.skip_next_sample {
            self.skip_next_sample = false;
            return Ok(());
        }
        let gpu = self.render_stats.gpu_time;
        self.live_frames.push(interval, work, gpu);
        self.run_frames.push(interval, work, gpu);
        if let Some(line) = self
            .route
            .as_mut()
            .and_then(|route| route.record(interval, work, &self.render_stats))
        {
            self.route_lines.push(line);
        }

        if self.last_frame.duration_since(self.last_report) >= metrics::REFRESH_INTERVAL {
            self.last_report = self.last_frame;
            self.refresh_hud()?;
        }
        Ok(())
    }

    /// Hands the renderer the current metrics panel, or removes it while it is hidden.
    fn refresh_hud(&mut self) -> Result<(), RenderError> {
        let settings_view = self.settings_view();
        let pack_view = (self.input_mode.page() == Page::ShaderPack).then(|| self.pack_view());
        let Some(renderer) = self.renderer.as_mut() else {
            return Ok(());
        };
        let mut rects = if self.hud_visible {
            let summary = self.live_frames.summary();
            let stream_stats = self
                .streamer
                .as_ref()
                .map(ChunkStreamer::stats)
                .unwrap_or_default();
            hud::panel(&hud::lines(
                summary.as_ref(),
                &self.render_stats,
                &stream_stats,
                self.frame_limit,
                self.selection.selected_name(),
            ))
        } else {
            Vec::new()
        };
        if let Some(window) = &self.window {
            let size = window.inner_size();
            if self.input_mode.is_paused() {
                // The menu covers the crosshair, which means nothing while nothing can be edited.
                rects.extend(match self.input_mode.page() {
                    Page::Main => hud::menu(size.width, size.height, self.input_mode.selected()),
                    Page::Settings => hud::settings_menu(size.width, size.height, &settings_view),
                    Page::ShaderPack => pack_view
                        .map(|view| hud::pack_menu(size.width, size.height, &view))
                        .unwrap_or_default(),
                });
            } else {
                // The crosshair is always visible, also while the metrics panel is hidden.
                rects.extend(hud::crosshair(size.width, size.height));
            }
        }
        renderer.set_overlay(&rects)
    }

    /// The menu button under the mouse cursor, if the main page is open and the cursor is on one.
    fn button_under_cursor(&self) -> Option<MenuButton> {
        let window = self.window.as_ref()?;
        if !self.input_mode.is_paused() || self.input_mode.page() != Page::Main {
            return None;
        }
        let size = window.inner_size();
        hud::button_at(
            &hud::menu_buttons(size.width, size.height),
            self.cursor.0,
            self.cursor.1,
        )
    }

    /// The settings row under the mouse cursor, if the settings page is open and the cursor is
    /// on one.
    fn settings_row_under_cursor(&self) -> Option<SettingsRow> {
        let window = self.window.as_ref()?;
        if !self.input_mode.is_paused() || self.input_mode.page() != Page::Settings {
            return None;
        }
        let size = window.inner_size();
        hud::settings_row_at(
            &hud::settings_layout(size.width, size.height),
            self.cursor.0,
            self.cursor.1,
        )
    }

    /// The row of the shader pack page under the mouse cursor, if that page is open and the
    /// cursor is on one.
    fn pack_row_under_cursor(&self) -> Option<usize> {
        let window = self.window.as_ref()?;
        if !self.input_mode.is_paused() || self.input_mode.page() != Page::ShaderPack {
            return None;
        }
        let size = window.inner_size();
        let rows = hud::pack_layout(size.width, size.height, &self.pack_view());
        hud::pack_row_at(&rows, self.cursor.0, self.cursor.1)
    }

    /// What the shader pack page shows: a label per row of the active pack and the warnings.
    fn pack_view(&self) -> hud::PackView {
        let manifest = active_pack(&self.shader_packs.available, &self.pack_settings)
            .map(|pack| &pack.manifest);
        hud::PackView {
            rows: shader_pack::rows(manifest)
                .into_iter()
                .map(|row| {
                    shader_pack::row_label(
                        row,
                        manifest,
                        &self.pack_settings,
                        &self.skipped_effects,
                    )
                })
                .collect(),
            selected: self.input_mode.pack_row(),
            notes: self.pack_notes.clone(),
        }
    }

    /// Hands the renderer the chosen shader pack with the chosen effects and options, or the
    /// built-in frame; collects what does not run for the page and prints each warning once.
    /// Waits for the GPU, so it runs at startup and after a change on the page only.
    ///
    /// # Errors
    /// [`RenderError::DeviceLost`] (the settings then say `shader_pack=none`, see
    /// [`Self::fail`]). Any other renderer error only leaves the
    /// built-in frame running, with a warning.
    fn apply_shader_pack(&mut self) -> Result<(), RenderError> {
        let Some(renderer) = self.renderer.as_mut() else {
            return Ok(());
        };
        let active = active_pack(&self.shader_packs.available, &self.pack_settings);
        let mut notes = self.shader_packs.problems.clone();
        if let (Some(id), None) = (&self.pack_settings.shader_pack, active) {
            notes.push(format!(
                "shader pack `{id}` is not installed; the built-in shaders run"
            ));
        }
        let mut skipped = Vec::new();
        let pack = active.map(|installed| {
            let mut read =
                |id: &vox_resources::ResourceId| packs::read_pack_shader(&installed.root, id);
            let (pack, unread) =
                shader_pack::build(&installed.manifest, &self.pack_settings, &mut read);
            skipped.extend(unread);
            pack
        });
        let rows = shader_pack::rows(active.map(|pack| &pack.manifest)).len();
        match renderer.set_shader_pack(pack.as_ref()) {
            Ok(refused) => skipped.extend(refused),
            Err(RenderError::DeviceLost) => return Err(RenderError::DeviceLost),
            Err(error) => notes.push(format!(
                "the shader pack cannot run ({error}); the built-in shaders run"
            )),
        }
        notes.extend(skipped.iter().map(ToString::to_string));
        for note in &notes {
            if self.printed_notes.insert(note.clone()) {
                eprintln!("warning: {note}");
            }
        }
        self.input_mode.set_pack_rows(rows);
        self.skipped_effects = skipped;
        self.pack_notes = notes;
        Ok(())
    }

    /// After the GPU device was lost while a shader pack ran (a pack shader may hang the GPU,
    /// decision 0021), writes `shader_pack=none` into the settings at once, so the next start
    /// runs the built-in shaders.
    fn forget_pack_after_device_loss(&mut self) {
        if self.pack_settings.shader_pack.is_none() {
            return;
        }
        eprintln!(
            "error: the GPU device was lost while a shader pack ran; the settings now say {}, so the next start uses the built-in shaders",
            PackSettings::default().to_text().trim()
        );
        self.stored_pack.shader_pack = None;
        self.settings_dirty = true;
        self.save_settings();
    }

    /// Moves the row `index` of the shader pack page by `steps` values and applies the result
    /// at once: another pack, an effect switched, another option value. Only that row's
    /// setting goes to the file.
    fn step_pack_row(&mut self, event_loop: &ActiveEventLoop, index: usize, steps: i32) {
        let manifest = active_pack(&self.shader_packs.available, &self.pack_settings)
            .map(|pack| &pack.manifest);
        let Some(&row) = shader_pack::rows(manifest).get(index) else {
            return;
        };
        let ids: Vec<&str> = self
            .shader_packs
            .available
            .iter()
            .map(|pack| pack.manifest.id.as_str())
            .collect();
        if !shader_pack::step(row, steps, &ids, manifest, &mut self.pack_settings) {
            return;
        }
        shader_pack::copy_row(row, manifest, &self.pack_settings, &mut self.stored_pack);
        self.settings_dirty = true;
        if let Err(error) = self.apply_shader_pack() {
            self.fail(event_loop, error);
            return;
        }
        self.refresh_after_toggle(event_loop);
    }

    /// What the settings page shows: the values and where they sit on their sliders.
    fn settings_view(&self) -> hud::SettingsView {
        let depth = self.depth_mode.max_horizon();
        let settings = self.settings;
        let horizon = Settings::horizon_slider(settings.view_radius, depth);
        let shown = settings.shown_horizon(depth);
        let radius = Settings::radius_slider();
        hud::SettingsView {
            horizon: (shown, horizon.fraction(shown)),
            view_radius: (settings.view_radius, radius.fraction(settings.view_radius)),
            selected: self.input_mode.row(),
        }
    }

    /// Moves the slider of `row` to the value `pick` chooses from the slider's range and its
    /// current value, and applies it at once: the horizon, fog and far plane change and the
    /// streamer selects the tiles again. Does nothing for the back row or an unchanged value.
    fn set_slider(
        &mut self,
        event_loop: &ActiveEventLoop,
        row: SettingsRow,
        pick: impl FnOnce(Slider, i32) -> i32,
    ) {
        let depth = self.depth_mode.max_horizon();
        let settings = self.settings;
        self.settings = match row {
            SettingsRow::DrawDistance => {
                let slider = Settings::horizon_slider(settings.view_radius, depth);
                // Moves from the horizon the game uses, which may be below the wanted one.
                settings.with_horizon(pick(slider, settings.shown_horizon(depth)), depth)
            }
            SettingsRow::DetailDistance => {
                let slider = Settings::radius_slider();
                settings.with_radius(pick(slider, settings.view_radius))
            }
            SettingsRow::ShaderPacks | SettingsRow::Back => return,
        };
        if self.settings == settings {
            return;
        }
        // Only the slider that moved goes to the file.
        match row {
            SettingsRow::DrawDistance => self.stored.horizon = self.settings.horizon,
            _ => self.stored.view_radius = self.settings.view_radius,
        }
        self.settings_dirty = true;
        self.apply_view_settings();
        self.refresh_after_toggle(event_loop);
    }

    /// Puts the slider of `row` where the cursor is in the window.
    fn drag_slider(&mut self, event_loop: &ActiveEventLoop, row: SettingsRow) {
        if self.input_mode.page() != Page::Settings {
            self.dragging = None;
            return;
        }
        let Some(size) = self.window.as_ref().map(|window| window.inner_size()) else {
            return;
        };
        let layout = hud::settings_layout(size.width, size.height);
        let Some(track) = layout.tracks.get(row.index()) else {
            return;
        };
        let fraction = hud::track_fraction(track, self.cursor.0);
        self.set_slider(event_loop, row, |slider, _| slider.value_at(fraction));
    }

    /// Takes the settings into use after the player changed them: the horizon the game can
    /// afford, the fog and far plane that follow it, and new tiles from the streamer.
    fn apply_view_settings(&mut self) {
        let horizon = view_distance::effective_horizon(
            self.settings.horizon,
            self.settings.view_radius,
            self.depth_mode.max_horizon(),
        );
        self.horizon = horizon.blocks;
        self.fog = view_distance::fog(self.settings.view_radius, self.horizon);
        self.far_plane = view_distance::far_plane(self.fog);
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.set_fog(self.fog);
        }
        if let Some(streamer) = self.streamer.as_mut() {
            streamer.set_view(self.settings.view_radius, self.horizon);
        }
    }

    /// Writes the settings if they changed since the last write; a failure is a warning only.
    fn save_settings(&mut self) {
        if !self.settings_dirty {
            return;
        }
        self.settings_dirty = false;
        if let Err(error) = self.stored.save(&self.stored_pack, &self.settings_path) {
            eprintln!(
                "warning: cannot save the settings to {}: {error}",
                self.settings_path.display()
            );
        }
    }

    /// Hides and captures the cursor while playing, and frees and shows it otherwise.
    ///
    /// Capturing is tried as `Locked` first: on Windows winit implements it by clipping the
    /// cursor to a one-pixel rectangle, and it succeeds there. `Confined` (the cursor stays
    /// inside the window) is the fallback for platforms that refuse `Locked`. Failures are
    /// logged, since a failed capture costs only the capture. Idempotent, so it is safe to
    /// call again whenever the state may have drifted.
    fn apply_cursor(&self) {
        let Some(window) = &self.window else {
            return;
        };
        if self.input_mode.is_playing() {
            if let Err(locked) = window.set_cursor_grab(CursorGrabMode::Locked) {
                if let Err(confined) = window.set_cursor_grab(CursorGrabMode::Confined) {
                    eprintln!(
                        "warning: cannot capture the mouse cursor (locking: {locked}; confining: {confined})"
                    );
                }
            }
            window.set_cursor_visible(false);
        } else {
            if let Err(error) = window.set_cursor_grab(CursorGrabMode::None) {
                eprintln!("warning: cannot release the mouse cursor: {error}");
            }
            window.set_cursor_visible(true);
        }
    }

    /// Runs `change` on the input mode and, if the mode or the menu selection changed, brings
    /// the window in line: the cursor, the held keys (forgotten when the menu opens, since
    /// their releases go to the menu) and the overlay.
    fn change_input_mode(
        &mut self,
        event_loop: &ActiveEventLoop,
        change: impl FnOnce(&mut InputMode),
    ) {
        let before = self.input_mode;
        change(&mut self.input_mode);
        if self.input_mode == before {
            return;
        }
        if before.page() == Page::Settings && self.input_mode.page() != Page::Settings {
            self.dragging = None;
            self.save_settings();
        }
        let effects = input_mode::effects(before.mode(), self.input_mode.mode());
        if effects.release_controls {
            self.controls.release_all();
        }
        if effects.apply_cursor {
            self.apply_cursor();
        }
        self.refresh_after_toggle(event_loop);
    }

    /// Uses a menu button: the mode change it asks for, or ending the game.
    fn use_menu_button(&mut self, event_loop: &ActiveEventLoop, button: Option<MenuButton>) {
        let mut outcome = Outcome::Continue;
        self.change_input_mode(event_loop, |input| {
            outcome = match button {
                Some(button) => input.activate(button),
                None => input.activate_selected(),
            };
        });
        if outcome == Outcome::Quit {
            event_loop.exit();
        }
    }

    /// A click on a settings row: a slider is grabbed and set to the cursor (the drag goes on
    /// until the button is released), the back button goes back.
    fn click_settings_row(&mut self, event_loop: &ActiveEventLoop, row: SettingsRow) {
        if row.is_slider() {
            self.dragging = Some(row);
            self.drag_slider(event_loop, row);
        } else {
            self.change_input_mode(event_loop, |input| input.activate_row(row));
        }
    }

    /// The figures of the whole run, for the line printed when the game ends, the triangles
    /// the last frame drew per tile level and what streaming held at the end (decision 0015
    /// budgets them).
    fn run_summary(&self) -> Option<String> {
        let summary = self.run_frames.summary()?;
        let stream = self
            .streamer
            .as_ref()
            .map(ChunkStreamer::stats)
            .unwrap_or_default();
        Some(format!(
            "Run summary (frames: {}, play time: {:.1?}): {summary} | last frame triangles by level {:?} | horizon {} blocks, {} columns and {} tiles loaded, {:.1} MiB of meshes | {}",
            summary.frames,
            summary.covered,
            self.render_stats.triangles_per_level,
            self.horizon,
            stream.loaded,
            stream.tiles_loaded,
            stream.mesh_bytes as f64 / BYTES_PER_MIB,
            self.fill.waiting_summary()
        ))
    }

    /// Moves the selected slider of the settings page, or the selected row of the shader pack
    /// page, `steps` steps; nothing on other pages or rows.
    fn step_selected(&mut self, event_loop: &ActiveEventLoop, steps: i32) {
        match self.input_mode.page() {
            Page::Settings => {
                let row = self.input_mode.row();
                self.set_slider(event_loop, row, |slider, value| {
                    slider.stepped(value, steps)
                });
            }
            Page::ShaderPack => {
                let row = self.input_mode.pack_row();
                self.step_pack_row(event_loop, row, steps);
            }
            Page::Main => {}
        }
    }

    /// Uses a row of the shader pack page (a click or Enter): the back button goes back, any
    /// other row moves to its next value.
    fn use_pack_row(&mut self, event_loop: &ActiveEventLoop, row: usize) {
        if self.input_mode.is_pack_back(row) {
            self.change_input_mode(event_loop, |input| input.activate_pack_row(row));
        } else {
            self.step_pack_row(event_loop, row, 1);
        }
    }

    /// Handles a key while the menu is open: Escape closes it (or goes back a page), Up/W and
    /// Down/S move the selection, Left/A and Right/D move a slider or change a pack row, Enter
    /// uses the selected button or row. Everything else is ignored.
    /// The selection keys repeat when held; Escape and Enter act on the press only.
    fn handle_menu_key(&mut self, event_loop: &ActiveEventLoop, code: KeyCode, repeat: bool) {
        match code {
            KeyCode::Escape if !repeat => self.change_input_mode(event_loop, InputMode::escape),
            KeyCode::ArrowUp | KeyCode::KeyW => {
                self.change_input_mode(event_loop, InputMode::select_previous);
            }
            KeyCode::ArrowDown | KeyCode::KeyS => {
                self.change_input_mode(event_loop, InputMode::select_next);
            }
            KeyCode::Enter | KeyCode::NumpadEnter if !repeat => {
                if self.input_mode.page() == Page::ShaderPack {
                    self.use_pack_row(event_loop, self.input_mode.pack_row());
                } else {
                    self.use_menu_button(event_loop, None);
                }
            }
            // Left and right move the selected slider or pack row one step; held keys repeat.
            KeyCode::ArrowLeft | KeyCode::KeyA => self.step_selected(event_loop, -1),
            KeyCode::ArrowRight | KeyCode::KeyD => self.step_selected(event_loop, 1),
            _ => {}
        }
    }

    /// Handles a keyboard event: Escape opens the menu, L toggles the frame limit, F3 shows or
    /// hides the metrics panel, and the movement keys go to the controls. The toggles act on
    /// the press only, not on the repeats of a held key. While the menu is open the menu gets
    /// the presses and releases are ignored (the controls were cleared when it opened).
    fn handle_key(
        &mut self,
        event_loop: &ActiveEventLoop,
        code: KeyCode,
        state: ElementState,
        repeat: bool,
    ) {
        let pressed = state == ElementState::Pressed;
        if self.input_mode.is_paused() {
            if pressed {
                self.handle_menu_key(event_loop, code, repeat);
            }
            return;
        }
        match code {
            KeyCode::Escape if pressed && !repeat => {
                self.change_input_mode(event_loop, InputMode::escape);
            }
            KeyCode::KeyL if pressed && !repeat => {
                self.frame_limit = !self.frame_limit;
                self.next_frame = Instant::now();
                self.refresh_after_toggle(event_loop);
            }
            KeyCode::KeyF if pressed && !repeat => self.controls.request_edit(EditAction::Place),
            // The block choice acts on the press only; a held key must not keep selecting.
            code if controls::is_slot_key(code) => {
                if pressed && !repeat {
                    self.controls.request_slot(code);
                }
            }
            KeyCode::KeyG if pressed && !repeat => {
                self.toggle_walking();
            }
            KeyCode::F3 if pressed && !repeat => {
                self.hud_visible = !self.hud_visible;
                self.refresh_after_toggle(event_loop);
            }
            _ => self.controls.set_key(code, pressed),
        }
    }

    /// Switches between flying and walking. Walking continues from where the camera is, at
    /// rest, and is refused while the box would be inside solid blocks (the player could not
    /// get out by walking); flying is always allowed.
    fn toggle_walking(&mut self) {
        if self.walking {
            self.walking = false;
            return;
        }
        let body = Body::from_eye(self.camera.position().to_array());
        let space = Space {
            world: &self.world,
            spans: &self.spans,
            liquid: self.liquid,
        };
        if body.is_free(space) {
            self.body = body;
            self.walking = true;
        }
    }

    /// Shows the effect of a toggle in the panel at once instead of at the next refresh.
    fn refresh_after_toggle(&mut self, event_loop: &ActiveEventLoop) {
        if let Err(error) = self.refresh_hud() {
            self.fail(event_loop, error);
        }
    }

    /// Remembers the error and asks the event loop to stop. Every error path ends here, so a
    /// lost GPU device, wherever it surfaced, makes the settings forget the shader pack.
    fn fail<E: Display + 'static>(&mut self, event_loop: &ActiveEventLoop, error: E) {
        if is_device_lost(&error) {
            self.forget_pack_after_device_loss();
        }
        self.error = Some(error.to_string());
        event_loop.exit();
    }
}

/// Whether `error` is [`RenderError::DeviceLost`], plain or boxed (startup returns boxed errors).
fn is_device_lost(error: &dyn Any) -> bool {
    let boxed = error
        .downcast_ref::<Box<dyn Error>>()
        .and_then(|boxed| boxed.downcast_ref::<RenderError>());
    matches!(
        error.downcast_ref::<RenderError>().or(boxed),
        Some(RenderError::DeviceLost)
    )
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() {
            if let Err(error) = self.start(event_loop) {
                self.fail(event_loop, error);
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(code) = event.physical_key {
                    self.handle_key(event_loop, code, event.state, event.repeat);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = (position.x as f32, position.y as f32);
                if let Some(row) = self.dragging {
                    self.drag_slider(event_loop, row);
                }
                // The mouse selects the button it is over, so Enter then uses that one too.
                if let Some(button) = self.button_under_cursor() {
                    self.change_input_mode(event_loop, |input| input.select(button));
                } else if let Some(row) = self.settings_row_under_cursor() {
                    self.change_input_mode(event_loop, |input| input.select_row(row));
                } else if let Some(row) = self.pack_row_under_cursor() {
                    self.change_input_mode(event_loop, |input| input.select_pack_row(row));
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } => self.dragging = None,
            // The right button has no use yet.
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                if self.input_mode.is_paused() {
                    // A click outside the buttons does nothing, and neither does the one that
                    // focused the window.
                    if input_mode::click_activates(self.controls.just_focused()) {
                        // Both asked first: the click that changes the page must not also
                        // hit what the new page shows under the cursor.
                        let (button, row, pack_row) = (
                            self.button_under_cursor(),
                            self.settings_row_under_cursor(),
                            self.pack_row_under_cursor(),
                        );
                        if let Some(button) = button {
                            self.use_menu_button(event_loop, Some(button));
                        } else if let Some(row) = row {
                            self.click_settings_row(event_loop, row);
                        } else if let Some(row) = pack_row {
                            self.use_pack_row(event_loop, row);
                        }
                    }
                } else {
                    self.controls.click();
                }
            }
            WindowEvent::MouseWheel { .. } if self.input_mode.is_paused() => {}
            WindowEvent::MouseWheel { delta, .. } => match delta {
                MouseScrollDelta::LineDelta(_, lines) => self.controls.scroll(lines),
                MouseScrollDelta::PixelDelta(pixels) => self.controls.scroll_pixels(pixels.y),
            },
            // Held keys would stay "held" forever, because their release goes to another window.
            // The menu opens too, which frees the cursor.
            WindowEvent::Focused(false) => {
                self.dragging = None;
                self.controls.release_all();
                self.change_input_mode(event_loop, InputMode::focus_lost);
            }
            WindowEvent::Focused(true) => {
                self.controls.focus_gained();
                self.change_input_mode(event_loop, InputMode::focus_gained);
                // Whatever the mode, the grab is set again: winit does not release it when
                // the focus is lost and only refreshes it while focused, so a paused window
                // must free the cursor the moment it is active again.
                self.apply_cursor();
            }
            WindowEvent::Moved(_) => self.update_frame_interval(),
            WindowEvent::Resized(size) => {
                if let Some(renderer) = self.renderer.as_mut() {
                    renderer.resize(size.width, size.height);
                }
                // While minimized nothing is drawn and the loop sleeps until the next event;
                // otherwise `about_to_wait` paces the frames.
                self.minimized = size.width == 0 || size.height == 0;
                if self.minimized {
                    event_loop.set_control_flow(ControlFlow::Wait);
                    self.skip_next_sample = true;
                } else {
                    // The crosshair belongs in the middle of the new size.
                    self.refresh_after_toggle(event_loop);
                }
            }
            WindowEvent::RedrawRequested => self.redraw(event_loop),
            _ => {}
        }
    }

    fn device_event(&mut self, _event_loop: &ActiveEventLoop, _id: DeviceId, event: DeviceEvent) {
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
            if self.input_mode.is_playing() {
                self.camera
                    .look(dx as f32 * LOOK_SENSITIVITY, dy as f32 * LOOK_SENSITIVITY);
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.controls.end_of_events();
        if self.minimized {
            return;
        }
        if !self.frame_limit {
            // No limit: ask for the next frame at once and never sleep, so the metrics show
            // what the game can really do. The GPU runs flat out.
            if let Some(window) = &self.window {
                window.request_redraw();
            }
            event_loop.set_control_flow(ControlFlow::Poll);
            return;
        }
        // Limited: draw at a steady rate and sleep in between, so the processor and the GPU
        // rest and window events are still handled promptly.
        let now = Instant::now();
        if now >= self.next_frame {
            if let Some(window) = &self.window {
                window.request_redraw();
            }
            // Counted from now, not from the old deadline: after a stall the game does not
            // try to catch up with a burst of frames.
            self.next_frame = now + self.frame_interval;
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(self.next_frame));
    }
}

/// Prints the messages waiting in `mods` to the error output, each tagged with its mod's id.
/// A closed error output is not a reason to stop the game (`eprintln!` would panic), so a
/// write error is ignored.
fn print_mod_messages(mods: &mut ModHost) {
    let mut output = io::stderr().lock();
    for message in mods.take_messages() {
        let _ = writeln!(output, "{}", mod_scripts::message_line(&message));
    }
}

/// Starts the scripts of `mods` (in load order), prints how each start ended, then what the
/// scripts printed while they ran. A failing script only disables its own mod.
fn start_mods(mods: &[DiscoveredMod]) -> ModHost {
    let (mut host, statuses) = ModHost::start(mods);
    for status in &statuses {
        let line = mod_scripts::status_line(status, mods);
        match status {
            ModStatus::Loaded { .. } => println!("{line}"),
            ModStatus::Disabled { .. } => eprintln!("warning: {line}"),
        }
    }
    print_mod_messages(&mut host);
    host
}

/// The pack of `packs` that `settings` chooses, if it is available.
fn active_pack<'a>(
    packs: &'a [InstalledPack],
    settings: &PackSettings,
) -> Option<&'a InstalledPack> {
    let id = settings.shader_pack.as_deref()?;
    packs.iter().find(|pack| pack.manifest.id == id)
}

/// The shader pack choices in the settings file at `path`; none when it is missing.
fn load_pack_settings(path: &Path) -> PackSettings {
    std::fs::read_to_string(path)
        .map(|text| PackSettings::parse(&text))
        .unwrap_or_default()
}

/// The renderer's borrowed view of the block textures the content loader built.
fn texture_layers(textures: &BlockTextures) -> TextureLayers<'_> {
    TextureLayers {
        size: textures.size,
        layer_count: textures.layer_count,
        pixels: &textures.pixels,
    }
}

fn main() -> ExitCode {
    let options = match cli::parse(env::args().skip(1)) {
        Ok(Command::Run(options)) => options,
        Ok(Command::Help) => {
            println!("{}", cli::usage());
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("{message}\n\n{}", cli::usage());
            return ExitCode::from(EXIT_USAGE);
        }
    };
    // Everything is read before the window opens, so a missing shader or a broken blocks file
    // is reported without flashing one.
    // A `--pack` with a `pack.json` is a shader pack: it is never stacked, so it cannot
    // replace the built-in shaders (decision 0021).
    let resource_packs: Vec<PathBuf> = options
        .packs
        .iter()
        .filter(|root| !packs::is_shader_pack(root))
        .cloned()
        .collect();
    let startup = match startup::assemble(
        &startup::mod_dirs(&options.mods),
        packs::built_in_pack(),
        &resource_packs,
    ) {
        Ok(startup) => startup,
        Err(errors) => {
            for error in errors {
                eprintln!("error: {error}");
            }
            return ExitCode::FAILURE;
        }
    };
    for root in &startup.missing_packs {
        eprintln!(
            "warning: the pack {} is not a directory, so it provides nothing",
            packs::describe_root(root)
        );
    }
    println!("{}", startup.load_order_line());
    let shaders = match packs::load_shaders(&startup.stack) {
        Ok(shaders) => shaders,
        Err(error) => {
            eprintln!("error: cannot load the shaders: {error}");
            return ExitCode::FAILURE;
        }
    };
    let content = match Content::new(&startup.stack, &startup.blocks_files) {
        Ok(content) => content,
        Err(error) => {
            eprintln!("error: cannot load the blocks: {error}");
            return ExitCode::FAILURE;
        }
    };
    for warning in &content.warnings {
        eprintln!("warning: {warning}");
    }
    println!(
        "Content: {} blocks, {} textures",
        content.registry.len(),
        content.textures.layer_count
    );
    let event_loop = match EventLoop::new() {
        Ok(event_loop) => event_loop,
        Err(error) => {
            eprintln!("cannot create the event loop: {error}");
            return ExitCode::FAILURE;
        }
    };
    event_loop.set_control_flow(ControlFlow::Poll);

    let mods = start_mods(&startup.mods);
    let shader_packs = packs::shader_packs(&packs::built_in_shader_packs_dir(), &options.packs);
    let mut app = App::new(options, shaders, content, mods, shader_packs);
    let result = event_loop.run_app(&mut app);
    // A slider moved just before the window closed is not lost.
    app.save_settings();
    // The summary is printed however the loop ended. A closed standard output is not a
    // reason to fail (`println!` would panic), so a write error is ignored.
    for line in &app.route_lines {
        let _ = writeln!(io::stdout(), "{line}");
    }
    if let Some(summary) = app.run_summary() {
        let _ = writeln!(io::stdout(), "{summary}");
    }
    if let Err(error) = result {
        eprintln!("event loop failed: {error}");
        return ExitCode::FAILURE;
    }
    match app.error {
        Some(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
        None => ExitCode::SUCCESS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_lost_device_makes_the_settings_forget_the_pack() {
        assert!(is_device_lost(&RenderError::DeviceLost));
        let boxed: Box<dyn Error> = Box::new(RenderError::DeviceLost);
        assert!(is_device_lost(&boxed));
        assert!(!is_device_lost(&RenderError::OutOfMeshMemory));
        let other: Box<dyn Error> = "other".into();
        assert!(!is_device_lost(&other));
        assert!(!is_device_lost(&"DeviceLost"));
    }

    #[test]
    fn a_full_mesh_pool_is_skipped_and_reported_once() {
        let mut uploader = MeshUploader::default();
        assert!(
            uploader
                .tolerate_full_pool(Err(RenderError::OutOfMeshMemory))
                .is_ok()
        );
        assert!(uploader.pool_full_reported);
        assert!(
            uploader
                .tolerate_full_pool(Err(RenderError::OutOfMeshMemory))
                .is_ok()
        );
        assert!(uploader.tolerate_full_pool(Ok(())).is_ok());
    }

    #[test]
    fn other_upload_errors_still_end_the_game() {
        let mut uploader = MeshUploader::default();
        let result = uploader.tolerate_full_pool(Err(RenderError::InvalidMesh("broken")));
        assert!(matches!(result, Err(RenderError::InvalidMesh(_))));
        assert!(!uploader.pool_full_reported);
    }
}
