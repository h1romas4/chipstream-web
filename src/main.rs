//! Player entry point and Bevy systems coordinating playback and the piano roll.
//!
//! Platform input, song loading, background scheduling, camera motion, and panel
//! controls live in separate modules. The decoder output-frame counter drives
//! visual and playlist timing; it does not measure device playback latency.

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{Receiver, Sender, TryRecvError},
    },
};

use bevy::{
    asset::{AssetMetaCheck, AssetPlugin},
    input::InputSystems,
    input_focus::tab_navigation::TabNavigationPlugin,
    light::{CascadeShadowConfigBuilder, NotShadowCaster},
    post_process::bloom::{Bloom, BloomPrefilter},
    prelude::*,
    window::WindowPlugin,
};
use chipstream::sequencer::channel_mute::StandardChannelMute;
#[cfg(target_arch = "wasm32")]
use chipstream_bevy::WebAudio;
use chipstream_bevy::{
    Ay8910EffectConfig, Ay8910Variant, Chip, Chipstream, ChipstreamPlugin, ControlError,
    EffectChannel, EffectOperation, OutputControl, PlaybackClock, PlaybackEvent,
    SequencerOperationId, SongChannel, SongOperation,
};
use chipstream_web::{
    VOICE_COLORS,
    piano_roll::{Note, PreviewSnapshot, future_offsets, key_channels, note_is_active},
    practice::{Direction, Grade, Judge},
    sfx,
    song::{SongFormat, SongMetadata},
};
use futures::StreamExt;
#[cfg(not(target_arch = "wasm32"))]
use native::{File, spawn_local};
#[cfg(target_arch = "wasm32")]
use wasm_bindgen_futures::spawn_local;
#[cfg(target_arch = "wasm32")]
use web_sys::File;

mod background;
#[cfg(target_arch = "wasm32")]
mod browser;
mod camera;
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
mod chrome;
mod gain;
mod input;
mod lane_layout;
mod loading;
mod mute;
#[cfg(not(target_arch = "wasm32"))]
mod native;
mod panel;
mod playlist;
mod practice_button;
#[cfg(feature = "christmas-snow")]
mod snow;
mod time_display;
use background::{Background, LoadedSong, ScheduledTrack, TrackStatus};
use camera::{CameraMotion, RollCamera, fit_camera};
use gain::{GainPart, GainValues};
use loading::{display_metadata, load_song, poll_duration, read_song, start_analysis};
use playlist::{DroppedFileKind, Playlist, YM2608_ROM_NAME, YMF278B_ROM_NAME, dropped_file_kind};

const CHROME_HEIGHT: f32 = if cfg!(any(
    target_os = "windows",
    target_os = "linux",
    target_os = "macos"
)) {
    36.0
} else {
    0.0
};

fn window_attributes() -> Window {
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    return chrome::window_attributes();
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    Window::default()
}

fn report_error(error: &str) {
    #[cfg(target_arch = "wasm32")]
    web_sys::console::error_1(&error.into());
    #[cfg(not(target_arch = "wasm32"))]
    eprintln!("{error}");
}

/// Initialize audio, application state, and the Bevy scene.
fn main() {
    let controls = Rc::new(Controls::default());
    let name = "nanodrive-theme.vgm";
    let (song, analysis, state, metadata) = match load_song(SONG)
        .map(|data| {
            Arc::new(LoadedSong {
                data,
                pdx: None,
                ym2608_rom: None,
                ymf278b_rom: None,
                format: SongFormat::Vgm,
            })
        })
        .and_then(|song| {
            let header = song.header()?;
            set_gain_chips(&controls, &header)?;
            controls.mute.borrow_mut().set_song(&header)?;
            let metadata = display_metadata(&song, name);
            Ok((song, metadata))
        })
        .and_then(|(song, metadata)| {
            start_analysis(Arc::clone(&song)).map(|analysis| (song, analysis, metadata))
        }) {
        Ok((song, analysis, metadata)) => (Some(song), Some(analysis), SongState::Ready, metadata),
        Err(error) => {
            report_error(&error);
            *controls.error.borrow_mut() = Some(error);
            (
                None,
                None,
                SongState::Failed,
                SongMetadata {
                    title: name.to_owned(),
                    composer: None,
                },
            )
        }
    };
    let mut app = App::new();
    app.insert_resource(ClearColor(Color::srgb(0.008, 0.016, 0.037)))
        .init_resource::<CameraMotion>()
        .init_resource::<PracticeState>()
        .init_resource::<LanePositions>()
        .add_plugins(
            DefaultPlugins
                .set(AssetPlugin {
                    meta_check: AssetMetaCheck::Never,
                    ..default()
                })
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        #[cfg(not(target_arch = "wasm32"))]
                        title: "ChipStream Player".into(),
                        #[cfg(not(target_arch = "wasm32"))]
                        resolution: (1280, 960).into(),
                        #[cfg(not(target_arch = "wasm32"))]
                        name: Some(env!("CARGO_BIN_NAME").into()),
                        #[cfg(target_arch = "wasm32")]
                        canvas: Some("#demo-canvas".into()),
                        #[cfg(target_arch = "wasm32")]
                        fit_canvas_to_parent: true,
                        #[cfg(target_arch = "wasm32")]
                        prevent_default_event_handling: false,
                        ..window_attributes()
                    }),
                    ..default()
                }),
        )
        .add_plugins(TabNavigationPlugin);
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    app.add_plugins(chrome::ChromePlugin);
    #[cfg(target_arch = "wasm32")]
    app.insert_non_send(WebAudio::new());
    // Native devices can request more than the default 1024 frames in one callback.
    #[cfg(not(target_arch = "wasm32"))]
    app.insert_resource(chipstream_bevy::NativeOutputConfig {
        buffer_blocks: std::num::NonZeroUsize::new(16).expect("16 is nonzero"),
    });
    app.add_plugins(ChipstreamPlugin)
        .insert_non_send(Player {
            controls: controls.clone(),
            playlist: None,
            pdx_files: Vec::new(),
            ym2608_rom_file: None,
            ymf278b_rom_file: None,
            auto_start: false,
            song,
            name: name.into(),
            title: metadata.title,
            composer: metadata.composer,
            has_pitched_chip: true,
            channel: None,
            state,
            analysis,
            end_frame: None,
            elapsed_frames: 0,
            next: None,
            next_loading: false,
            next_error: None,
            background: None,
            background_queue: VecDeque::new(),
            current_status: None,
            render_finished: false,
            notes: Vec::new(),
            origin: Arc::new(AtomicU32::new(0)),
            origin_ready: Arc::new(AtomicBool::new(false)),
            entities: HashMap::new(),
            gain_revision: 0,
            gain_pending: None,
        })
        .add_plugins((panel::PanelPlugin, practice_button::PracticeButtonPlugin))
        .init_resource::<EffectState>()
        .add_systems(Startup, (setup, setup_effects))
        .add_systems(PreUpdate, update_effects.after(InputSystems))
        .add_systems(
            PostUpdate,
            update_start_bounds.after(bevy::ui::UiSystems::Layout),
        )
        .add_systems(
            Update,
            (
                effect_events,
                update_playback,
                update_lane_positions,
                judge_practice,
                animate_note_fragments,
                fit_camera,
                animate_practice_feedback,
                update_start_prompt,
                draw_roll,
                update_keys,
            )
                .chain(),
        );
    #[cfg(feature = "christmas-snow")]
    app.add_plugins(snow::SnowPlugin);
    #[cfg(target_arch = "wasm32")]
    {
        let audio = app.world().non_send::<WebAudio>().clone();
        let output = app.world().resource::<OutputControl>().clone();
        if let Err(error) = browser::install_controls(audio, output, controls) {
            report_error(&error);
            return;
        }
    }
    #[cfg(target_os = "linux")]
    app.add_systems(PreUpdate, native::wayland_drops.before(native::input));
    #[cfg(not(target_arch = "wasm32"))]
    {
        native::queue_startup_files(&controls, std::env::args_os().skip(1).map(Into::into));
        app.add_systems(Last, native::check_output.run_if(run_once))
            .add_systems(
                PreUpdate,
                native::input
                    .after(InputSystems)
                    .before(practice_button::collect_tap),
            );
    }
    app.run();
}

/// Demo song loaded before the user drops any files.
const SONG: &[u8] = include_bytes!("../assets/vgm/nanodrive-theme.vgm");
/// Maximum accepted size of a dropped chip ROM.
const MAX_ROM_BYTES: u64 = 64 * 1024 * 1024;
/// Inclusive MIDI pitch range displayed on the keyboard.
const FIRST_PITCH: u8 = 21;
const LAST_PITCH: u8 = 108;
const WHITE_KEY_COUNT: usize = 52;
const WHITE_KEY_WIDTH: f32 = 0.48;
const KEYBOARD_WIDTH: f32 = WHITE_KEY_COUNT as f32 * WHITE_KEY_WIDTH;
/// Duration of the visible look-ahead window.
const TRAIL_SECONDS: u32 = 8;
/// Extra analysis look-ahead beyond the visible window.
const PREVIEW_BUFFER_SECONDS: u32 = 1;
const NOTE_APPEAR_SECONDS: f32 = 1.0;
const TRAIL_SPEED: f32 = 1.8;
const TRAIL_DEPTH: f32 = TRAIL_SECONDS as f32 * TRAIL_SPEED;
/// Audio output and song-relative preview rate, in frames per second.
const OUTPUT_RATE: u32 = 48_000;
/// Gap scheduled between playlist songs, in output frames.
const PLAYLIST_GAP_FRAMES: u32 = OUTPUT_RATE;
const CHANNEL_HEIGHT: f32 = 0.50;
const NOTE_HEIGHT: f32 = 0.34;
const KEY_PRESS_ANGLE: f32 = 0.13;
const KEY_PRESS_SECONDS: f32 = 0.055;
const KEY_RELEASE_SECONDS: f32 = 0.12;

/// Controls shared by input handlers and Bevy systems.
///
/// The gesture handlers set requests synchronously; the Bevy update loop
/// consumes them and coordinates asynchronous file and audio operations.
#[derive(Default)]
struct Controls {
    /// Whether gesture-based playback controls are currently enabled.
    enabled: Cell<bool>,
    /// Requested audio running state.
    running: Cell<bool>,
    /// Whether the current playback has ended.
    ended: Cell<bool>,
    /// Whether song playback has been started.
    started: Cell<bool>,
    /// Whether a browser gesture has started the audio context.
    #[cfg(target_arch = "wasm32")]
    output_started: Cell<bool>,
    /// Request to create or start the current song.
    start_requested: Cell<bool>,
    /// Request to advance the playlist.
    next_requested: Cell<bool>,
    /// Whether a later playlist entry exists.
    has_next: Cell<bool>,
    /// Error waiting to be presented by the player.
    error: RefCell<Option<String>>,
    /// Whether a dropped file is being read.
    loading_file: Cell<bool>,
    /// Generation used to discard stale current-file loads.
    file_generation: Cell<u64>,
    /// Newly dropped files awaiting processing.
    dropped_files: RefCell<Option<Vec<File>>>,
    /// Completed current-file load and its original name.
    dropped_file: RefCell<Option<(String, Result<Arc<LoadedSong>, String>)>>,
    /// Generation used to discard stale next-file loads.
    next_generation: Cell<u64>,
    /// Completed next-file load and its original name.
    next_file: RefCell<Option<(String, Result<Arc<LoadedSong>, String>)>>,
    /// Gain values and UI layout revisions.
    gains: RefCell<GainControls>,
    /// Shared mute policy, panel rows, and focused voice.
    mute: RefCell<mute::MutePanel>,
    /// Whether a panel operation failed.
    mute_error: Cell<bool>,
    /// Panel bounds used to exclude UI gestures from playback controls.
    panel_bounds: Cell<Option<Rect>>,
    /// Bounds of the visible start prompt, which takes precedence over the panel.
    start_bounds: Cell<Option<Rect>>,
    /// Whether keyboard focus belongs to the panel.
    panel_has_focus: Cell<bool>,
    /// Request to clear panel keyboard focus.
    clear_panel_focus: Cell<bool>,
    /// Circular practice-button hit area in logical screen coordinates.
    practice_tap_area: Cell<Option<(Vec2, f32)>>,
    /// Pending tap on the practice control.
    practice_tap: Cell<bool>,
}

impl Controls {
    /// Invalidate pending reads before the new selection reaches the update loop.
    fn drop_files(&self, mut files: Vec<File>) {
        files.retain(|file| dropped_file_kind(&file.name()).is_some());
        if files.is_empty() {
            return;
        }
        self.file_generation
            .set(self.file_generation.get().wrapping_add(1));
        self.loading_file.set(true);
        self.enabled.set(false);
        self.error.borrow_mut().take();
        self.dropped_file.borrow_mut().take();
        self.next_requested.set(false);
        *self.dropped_files.borrow_mut() = Some(files);
    }

    fn request_next(&self, output: &OutputControl) {
        output.resume();
        self.error.borrow_mut().take();
        self.next_requested.set(true);
    }

    fn pointer_target(&self, position: Vec2) -> input::PointerTarget {
        let start = (!self.started.get() && self.enabled.get() && !self.loading_file.get())
            .then(|| self.start_bounds.get())
            .flatten();
        let practice = self
            .mute
            .borrow()
            .focused()
            .is_some()
            .then(|| self.practice_tap_area.get())
            .flatten();
        input::pointer_target(position, start, practice, self.panel_bounds.get())
    }

    fn toggle_audio(&self, output: &OutputControl) {
        if !self.enabled.get() {
            return;
        }
        let ended = self.ended.get();
        let running = !self.running.get() || ended;
        if running {
            output.resume();
            if !self.started.get() || ended {
                self.ended.set(false);
                self.started.set(true);
                self.start_requested.set(true);
            }
        } else {
            output.pause();
        }
        self.error.borrow_mut().take();
        self.running.set(running);
    }
}

/// State of the sound-effect channel on the shared audio worker.
#[derive(Resource, Default)]
struct EffectState {
    /// Effect channel, once its creation was queued.
    channel: Option<EffectChannel>,
    /// Most recent asynchronous worker error.
    error: Option<String>,
    /// Gain revision most recently queued for the effect channel.
    gain_revision: u64,
}

/// Focused voice and note-judgment state for practice input.
#[derive(Resource, Default)]
struct PracticeState {
    /// Global lane currently being practiced.
    lane: Option<u16>,
    /// Shared origin identifying the song currently being judged.
    origin: Option<Arc<AtomicU32>>,
    /// Timing and direction history for the selected lane.
    judge: Judge,
}

/// Animated visual ordering of piano-roll lanes.
#[derive(Resource, Default)]
struct LanePositions(lane_layout::LaneLayout);

/// Short-lived feedback displayed after a successful practice input.
#[derive(Component)]
struct PracticeFeedback {
    /// Hit note's pitch and global lane.
    pitch: u8,
    lane: u16,
    /// Total lane count used to position the feedback.
    lanes: u16,
    /// Time since the hit, in seconds.
    age: f32,
    /// Judgment used to select the feedback color.
    grade: Grade,
}

/// Animated fragment emitted when a practice note is hit.
#[derive(Component)]
struct NoteFragment {
    /// Initial position and velocity in world coordinates.
    origin: Vec3,
    velocity: Vec3,
    /// Angular velocity for each axis.
    rotation_speed: Vec3,
    /// Starting size before the fragment shrinks.
    scale: Vec3,
    /// Time since the hit, in seconds.
    age: f32,
}

/// Create the YM2149 effect channel on the song's chipstream worker.
fn setup_effects(
    mut chipstream: ResMut<Chipstream>,
    mut state: ResMut<EffectState>,
    player: NonSend<Player>,
) {
    match chipstream.create_effect_with_config(
        Ay8910EffectConfig {
            clock: sfx::YM2149_CLOCK,
            variant: Ay8910Variant::Ym2149 {
                divide_clock: false,
            },
        },
        0.3,
    ) {
        Ok(channel) => state.channel = Some(channel),
        Err(error) => {
            let error = format!("Could not create YM2149 effect: {error}");
            report_error(&error);
            *player.controls.error.borrow_mut() = Some(error);
        }
    }
}

/// Collect asynchronous effect-worker failures.
fn effect_events(mut state: ResMut<EffectState>, mut events: MessageReader<PlaybackEvent>) {
    for event in events.read() {
        match event {
            PlaybackEvent::EffectError {
                channel,
                operation,
                message,
            } if state.channel == Some(*channel) => {
                if *operation == Some(EffectOperation::Create) || operation.is_none() {
                    state.channel = None;
                }
                state.error = Some(format!("YM2149 effect failed: {message}"));
            }
            _ => {}
        }
    }
}

/// Apply master gain and submit effects to the shared output.
fn update_effects(
    keys: Res<ButtonInput<KeyCode>>,
    tap: Res<practice_button::PracticeTap>,
    chipstream: Res<Chipstream>,
    clock: Res<PlaybackClock>,
    output: Res<OutputControl>,
    mut state: ResMut<EffectState>,
    player: NonSend<Player>,
) {
    if let Some(error) = state.error.take() {
        report_error(&error);
        *player.controls.error.borrow_mut() = Some(error);
    }
    let (gain, revision) = {
        let gains = player.controls.gains.borrow();
        (gains.values.effect_gain(), gains.revision)
    };
    if let Some(channel) = state.channel
        && state.gain_revision != revision
    {
        match chipstream.set_effect_gain(channel, gain, 0) {
            Ok(()) => {
                state.gain_revision = revision;
            }
            Err(ControlError::QueueFull) => {}
            Err(error) => {
                state.gain_revision = revision;
                let error = format!("Could not queue effect gain: {error}");
                report_error(&error);
                *player.controls.error.borrow_mut() = Some(error);
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    if !player.controls.output_started.get() {
        return;
    }
    if !sfx::effects_allowed(
        player.controls.started.get(),
        player.controls.running.get(),
        player.controls.ended.get(),
        output.is_paused(),
    ) {
        return;
    }
    let Some(sound) = sfx::pressed_sound(&keys, tap.pressed) else {
        return;
    };
    let Some(channel) = state.channel else {
        return;
    };
    if let Err(error) =
        chipstream.replace_effect_writes(channel, sfx::writes(sound, clock.sample_rate()))
    {
        let error = format!("Could not queue YM2149 effect: {error}");
        report_error(&error);
        *player.controls.error.borrow_mut() = Some(error);
    }
}

/// Current gain values and revisions used to synchronize worker state.
#[derive(Default)]
struct GainControls {
    /// Current user-selected gains.
    values: GainValues,
    /// Chip and output controls visible for the active song.
    rows: Vec<(Chip, GainPart)>,
    /// Revision incremented when gain values change.
    revision: u64,
    /// Revision incremented when the available controls change.
    layout_revision: u64,
}

/// State of the song currently presented in the UI.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SongState {
    /// Loaded and awaiting a user gesture.
    Ready,
    /// Reading song and companion files.
    Loading,
    /// Preparing the sequencer or waiting for the start event.
    Starting,
    /// Song playback has started.
    Playing,
    /// Playback has finished.
    Finished,
    /// Loading, playback, or analysis failed.
    Failed,
}

/// Playback, playlist, analysis, and presentation state for the player.
///
/// `origin` is a wrapping decoder-frame position; note positions and
/// `end_frame` are relative to that origin. The background queue can advance
/// independently while browser rendering is throttled.
struct Player {
    /// Shared input requests and UI settings.
    controls: Rc<Controls>,
    /// Ordered song files in the current drop.
    playlist: Option<Playlist<File>>,
    /// Dropped sample banks available to MDX files.
    pdx_files: Vec<File>,
    /// Optional dropped YM2608 rhythm ROM.
    ym2608_rom_file: Option<File>,
    /// Optional dropped YMF278B ROM.
    ymf278b_rom_file: Option<File>,
    /// Whether to start automatically after the current load.
    auto_start: bool,
    /// Current song bytes and companion data.
    song: Option<Arc<LoadedSong>>,
    /// Original filename, display title, and optional composer.
    name: String,
    /// Display title extracted from the current song.
    title: String,
    /// Optional composer extracted from the current song.
    composer: Option<String>,
    /// Whether the preview supports a pitched voice for this song.
    has_pitched_chip: bool,
    /// Current audio-worker song channel.
    channel: Option<SongChannel>,
    /// State presented by the player.
    state: SongState,
    /// Incremental note and duration analysis.
    analysis: Option<Analysis>,
    /// Completed preview duration relative to the song origin.
    end_frame: Option<u32>,
    /// Last displayed elapsed song position in output frames.
    elapsed_frames: u32,
    /// Prepared next song and whether its load is in progress.
    next: Option<NextSong>,
    /// Whether the next playlist file is currently loading.
    next_loading: bool,
    /// Deferred next-song load or scheduling error.
    next_error: Option<String>,
    /// Independent scheduler and tracks pending UI catch-up.
    background: Option<Background>,
    /// Scheduled tracks not yet prepared for display.
    background_queue: VecDeque<ScheduledTrack>,
    /// Worker preparation and completion state for the current track.
    current_status: Option<Arc<TrackStatus>>,
    /// Whether the audio worker has finished rendering this track.
    render_finished: bool,
    /// Retained preview notes for the current song.
    notes: Vec<Note>,
    /// Start frame reported by the audio worker.
    origin: Arc<AtomicU32>,
    /// Whether the current origin has been reported.
    origin_ready: Arc<AtomicBool>,
    /// Spawned note entities keyed by current/next song and note ID.
    entities: HashMap<(bool, u64), Entity>,
    /// Last accepted gain revision and any queued sequencer operation.
    gain_revision: u64,
    /// Operation identifier and revision awaiting an audio-worker response.
    gain_pending: Option<(SequencerOperationId, u64)>,
}

impl Player {
    /// Prefer the completed preview duration, then the measured duration.
    fn known_end_frame(&self) -> Option<u32> {
        self.end_frame.or_else(|| {
            self.analysis
                .as_ref()
                .and_then(|analysis| analysis.duration)
        })
    }
}

/// A prepared playlist entry waiting for its decoder-frame boundary.
struct NextSong {
    /// Original filename for the upcoming track.
    name: String,
    /// Title and optional composer displayed after the transition.
    title: String,
    composer: Option<String>,
    /// Song data retained before the transition.
    song: Arc<LoadedSong>,
    /// VGM-compatible chip layout for gain and mute controls.
    header: soundlog::vgm::VgmHeader,
    /// Incremental preview and duration workers.
    analysis: Analysis,
    /// Preview notes available before the song begins.
    notes: Vec<Note>,
    /// Whether the song declares a supported pitched chip.
    has_pitched_chip: bool,
    /// Completed preview duration in song-relative output frames.
    end_frame: Option<u32>,
    /// Mute policy attached to the upcoming sequencer.
    policy: Arc<StandardChannelMute>,
    /// Scheduled channel and whether preparation has completed.
    channel: Option<SongChannel>,
    /// Whether the worker has prepared the scheduled channel.
    prepared: bool,
    /// Scheduled start on the wrapping decoder output timeline.
    origin: Option<u32>,
    /// Applied and pending gain revisions for this song.
    gain_revision: u64,
    /// Queued gain operation and its associated revision.
    gain_pending: Option<(SequencerOperationId, u64)>,
    /// Whether the audio worker has finished rendering the song.
    render_finished: bool,
    /// Preparation and completion flags shared with the scheduler.
    status: Option<Arc<TrackStatus>>,
    /// Playlist index associated with a background-scheduled track.
    playlist_index: Option<usize>,
}

/// Channels and progress for asynchronous piano-roll and duration analysis.
struct Analysis {
    /// Positions requested from the preview worker.
    requests: Sender<u32>,
    /// Incremental note snapshots or analysis errors.
    results: Receiver<Result<PreviewSnapshot, String>>,
    /// One-shot duration measurement and its finite result, if available.
    duration_results: Option<Receiver<Result<chipstream::sequencer::PlaybackDuration, String>>>,
    duration: Option<u32>,
    /// Most recently requested song-relative frame.
    requested: u32,
    /// Whether a preview request is awaiting a result.
    pending: bool,
    /// Whether at least one preview snapshot is available.
    ready: bool,
    /// Whether preview analysis reached the song end.
    done: bool,
}

/// Reusable mesh and materials for piano keys and note intervals.
#[derive(Resource)]
struct RollAssets {
    /// Shared box mesh for keys and note intervals.
    cube: Handle<Mesh>,
    /// Lane-colored materials for upcoming notes.
    notes: Vec<Handle<StandardMaterial>>,
    /// Lane-colored materials for currently sounding notes.
    active_notes: Vec<Handle<StandardMaterial>>,
    /// Muted visual materials for lanes outside practice focus.
    dim_notes: Vec<Handle<StandardMaterial>>,
    /// Default materials for inactive white and black keys.
    white_key: Handle<StandardMaterial>,
    black_key: Handle<StandardMaterial>,
}

/// Piano key geometry and its current press animation.
#[derive(Component)]
struct Key {
    /// MIDI pitch represented by the key.
    pitch: u8,
    /// Whether this is a black key.
    black: bool,
    /// Resting height in world coordinates.
    height: f32,
    /// Interpolated press amount from zero to one.
    press: f32,
}

/// Marker for playback status text.
#[derive(Component)]
struct StatusText;

/// Marker for available playback actions.
#[derive(Component)]
struct ActionText;

/// Marker for the current song title.
#[derive(Component)]
struct TitleText;

/// Marker for the current composer.
#[derive(Component)]
struct ComposerText;

/// Marker for playback and playlist position.
#[derive(Component)]
struct TimeText;

/// Marker for the central play icon.
#[derive(Component)]
struct StartMarker;

/// Marker for the animated icon in the central play prompt.
#[derive(Component)]
struct StartIcon;

/// Rebuild the list of gain controls from the song's chip instances.
fn set_gain_chips(controls: &Controls, header: &soundlog::vgm::VgmHeader) -> Result<(), String> {
    let mut gains = controls.gains.borrow_mut();
    gains.rows.clear();
    for chip in gain::song_chips(header) {
        for &(part, _) in GainPart::controls(&chip) {
            gains.rows.push((chip.clone(), part));
        }
    }
    gains.layout_revision = gains.layout_revision.wrapping_add(1);
    Ok(())
}

/// Queue master and per-chip gain updates for a song channel.
fn queue_song_gain(
    chipstream: &mut Chipstream,
    channel: SongChannel,
    values: GainValues,
) -> Result<SequencerOperationId, ControlError> {
    chipstream.set_gain(channel, values.song_gain(), 0)?;
    chipstream.with_sequencer(channel, move |sequencer| gain::apply(sequencer, &values))
}

/// Read the selected playlist song and ignore results from stale requests.
fn read_playlist_file(
    controls: &Rc<Controls>,
    file: File,
    pdx_files: Vec<File>,
    ym2608_rom_file: Option<File>,
    ymf278b_rom_file: Option<File>,
) {
    let generation = controls.file_generation.get().wrapping_add(1);
    controls.file_generation.set(generation);
    controls.loading_file.set(true);
    controls.enabled.set(false);
    controls.dropped_file.borrow_mut().take();
    let controls = controls.clone();
    spawn_local(async move {
        let name = file.name();
        let result = read_song(
            &file,
            &pdx_files,
            ym2608_rom_file.as_ref(),
            ymf278b_rom_file.as_ref(),
        )
        .await;
        if controls.file_generation.get() == generation {
            *controls.dropped_file.borrow_mut() = Some((name, result));
        }
    });
}

/// Load the next playlist file and ignore results from superseded requests.
fn read_next_file(player: &mut Player) {
    let Some(file) = player.playlist.as_ref().and_then(Playlist::next).cloned() else {
        return;
    };
    let controls = player.controls.clone();
    let pdx_files = player.pdx_files.clone();
    let ym2608_rom_file = player.ym2608_rom_file.clone();
    let ymf278b_rom_file = player.ymf278b_rom_file.clone();
    let generation = controls.next_generation.get().wrapping_add(1);
    controls.next_generation.set(generation);
    controls.next_file.borrow_mut().take();
    player.next_loading = true;
    spawn_local(async move {
        let name = file.name();
        let result = read_song(
            &file,
            &pdx_files,
            ym2608_rom_file.as_ref(),
            ymf278b_rom_file.as_ref(),
        )
        .await;
        if controls.next_generation.get() == generation {
            *controls.next_file.borrow_mut() = Some((name, result));
        }
    });
}

/// Cancel a pending next-song load and stop any accepted scheduled channel.
fn clear_next(player: &mut Player, chipstream: &Chipstream) -> Result<(), String> {
    player
        .controls
        .next_generation
        .set(player.controls.next_generation.get().wrapping_add(1));
    player.controls.next_file.borrow_mut().take();
    player.next_loading = false;
    player.next_error = None;
    if let Some(next) = player.next.take()
        && let Some(channel) = next.channel
        && !next.render_finished
    {
        chipstream
            .stop(channel)
            .map_err(|error| format!("Could not cancel next song: {error}"))?;
    }
    Ok(())
}

/// Cancel background scheduling and clear its UI state once cancellation completes.
fn cancel_background(player: &mut Player) -> Result<bool, String> {
    let Some(background) = &player.background else {
        return Ok(true);
    };
    if !background.cancel(player.channel)? {
        return Ok(false);
    }
    player.background = None;
    player.background_queue.clear();
    player.current_status = None;
    if let Some(next) = &mut player.next {
        next.channel = None;
    }
    Ok(true)
}

/// Respond to worker requests by loading playlist files sequentially.
fn start_background_loader(
    player: &Player,
    mut requests: futures::channel::mpsc::UnboundedReceiver<()>,
    sender: Sender<background::LoadedFile>,
) {
    let files = player
        .playlist
        .as_ref()
        .expect("background playback has a playlist")
        .remaining()
        .to_vec();
    let controls = player.controls.clone();
    let generation = controls.next_generation.get();
    let pdx_files = player.pdx_files.clone();
    let ym2608_rom_file = player.ym2608_rom_file.clone();
    let ymf278b_rom_file = player.ymf278b_rom_file.clone();
    spawn_local(async move {
        let mut files = files.into_iter();
        while requests.next().await.is_some() {
            if controls.next_generation.get() != generation {
                break;
            }
            let Some(file) = files.next() else {
                if sender
                    .send(("Playlist".into(), Err("Requested too many files".into())))
                    .is_err()
                {
                    report_error("Playlist file loader stopped unexpectedly");
                }
                break;
            };
            let name = file.name();
            let result = read_song(
                &file,
                &pdx_files,
                ym2608_rom_file.as_ref(),
                ymf278b_rom_file.as_ref(),
            )
            .await;
            if controls.next_generation.get() != generation || sender.send((name, result)).is_err()
            {
                break;
            }
        }
    });
}

/// Prepare the next scheduled track for display and piano-roll analysis.
fn prepare_background_next(player: &mut Player) -> Result<(), String> {
    if player.next.is_some() {
        return Ok(());
    }
    let Some(item) = player.background_queue.pop_front() else {
        return Ok(());
    };
    let header = item.song.header()?;
    let metadata = display_metadata(&item.song, &item.name);
    let mut analysis = start_analysis(Arc::clone(&item.song))?;
    analysis.duration = Some(item.duration);
    player.next = Some(NextSong {
        name: item.name,
        title: metadata.title,
        composer: metadata.composer,
        song: item.song,
        header,
        analysis,
        notes: Vec::new(),
        has_pitched_chip: false,
        end_frame: None,
        policy: item.policy,
        channel: Some(item.channel),
        prepared: item.status.prepared.load(Ordering::Acquire),
        origin: Some(item.origin),
        gain_revision: item.gain_revision,
        gain_pending: None,
        render_finished: item.status.finished.load(Ordering::Acquire),
        status: Some(item.status),
        playlist_index: Some(item.index),
    });
    Ok(())
}

/// Advance to the next file and request its asynchronous load.
fn advance_playlist(player: &mut Player, auto_start: bool) {
    let Some(playlist) = &mut player.playlist else {
        return;
    };
    let Some(file) = playlist.advance().cloned() else {
        return;
    };
    player.controls.has_next.set(playlist.has_next());
    player.auto_start = auto_start;
    player.title = file.name();
    player.composer = None;
    if player.state == SongState::Finished {
        player.channel = None;
    }
    read_playlist_file(
        &player.controls,
        file,
        player.pdx_files.clone(),
        player.ym2608_rom_file.clone(),
        player.ymf278b_rom_file.clone(),
    );
}

/// Build the keyboard, lighting, camera, and playback status UI.
fn setup(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    #[cfg(target_arch = "wasm32")] asset_server: Res<AssetServer>,
    #[cfg(not(target_arch = "wasm32"))] mut fonts: ResMut<Assets<Font>>,
) {
    #[cfg(target_arch = "wasm32")]
    let metadata_font: Handle<Font> = asset_server.load("fonts/NotoSansJP.ttf");
    #[cfg(not(target_arch = "wasm32"))]
    let metadata_font = fonts.add(Font::from_bytes(
        include_bytes!("../assets/fonts/NotoSansJP.ttf").to_vec(),
    ));
    let cube = meshes.add(Cuboid::new(1.0, 1.0, 1.0));
    let material = |color: Color| StandardMaterial {
        base_color: color,
        unlit: true,
        ..default()
    };
    let dark = materials.add(StandardMaterial {
        base_color: Color::srgb(0.02, 0.04, 0.07),
        perceptual_roughness: 0.9,
        reflectance: 0.0,
        ..default()
    });
    let white = materials.add(StandardMaterial {
        base_color: Color::srgb(0.34, 0.58, 0.66),
        perceptual_roughness: 0.7,
        ..default()
    });
    let black = materials.add(StandardMaterial {
        base_color: Color::srgb(0.04, 0.12, 0.19),
        perceptual_roughness: 0.55,
        ..default()
    });
    let grid = materials.add(material(Color::srgb(0.04, 0.24, 0.33)));
    let fine_grid = materials.add(material(Color::srgb(0.018, 0.09, 0.14)));
    let playhead = materials.add(material(Color::srgb(0.24, 0.94, 0.87)));
    let channel_colors = VOICE_COLORS.map(|[red, green, blue]| Color::srgb(red, green, blue));
    let notes: Vec<_> = channel_colors
        .iter()
        .map(|&color| {
            let glow = color.to_linear();
            materials.add(StandardMaterial {
                base_color: color,
                emissive: LinearRgba::new(
                    glow.red * 0.15,
                    glow.green * 0.15,
                    glow.blue * 0.15,
                    1.0,
                ),
                perceptual_roughness: 0.55,
                ..default()
            })
        })
        .collect();
    let active_notes = channel_colors
        .iter()
        .map(|&color| {
            let glow = color.to_linear();
            let intensity = 8.0 / 3.0;
            materials.add(StandardMaterial {
                base_color: color,
                emissive: LinearRgba::new(
                    glow.red * intensity,
                    glow.green * intensity,
                    glow.blue * intensity,
                    1.0,
                ),
                perceptual_roughness: 0.55,
                ..default()
            })
        })
        .collect();
    let dim_notes = channel_colors
        .iter()
        .map(|&color| {
            materials.add(StandardMaterial {
                base_color: color.with_alpha(0.10),
                alpha_mode: AlphaMode::Blend,
                perceptual_roughness: 0.55,
                ..default()
            })
        })
        .collect();

    commands.spawn((
        Camera3d::default(),
        Bloom {
            intensity: 0.18,
            prefilter: BloomPrefilter {
                threshold: 2.0,
                threshold_softness: 0.3,
            },
            ..Bloom::OLD_SCHOOL
        },
        Transform::from_xyz(10.0, 15.0, 16.0).looking_at(Vec3::new(0.0, 0.0, -5.0), Vec3::Y),
        RollCamera,
    ));
    commands.spawn((
        DirectionalLight {
            illuminance: 12_000.0,
            shadow_maps_enabled: true,
            ..default()
        },
        Transform::from_xyz(-10.0, 20.0, 8.0).looking_at(Vec3::ZERO, Vec3::Y),
        CascadeShadowConfigBuilder {
            num_cascades: 1,
            maximum_distance: 80.0,
            ..default()
        }
        .build(),
    ));
    spawn_box(
        &mut commands,
        &cube,
        &dark,
        Vec3::new(0.0, -0.25, -TRAIL_DEPTH * 0.5 + 0.4),
        Vec3::new(KEYBOARD_WIDTH + 0.9, 0.3, TRAIL_DEPTH + 1.6),
    );
    for pitch in FIRST_PITCH..=LAST_PITCH {
        let x = pitch_x(pitch);
        let is_black = is_black_key(pitch);
        let height = if is_black { 0.30 } else { 0.12 };
        commands.spawn((
            Mesh3d(cube.clone()),
            MeshMaterial3d(if is_black {
                black.clone()
            } else {
                white.clone()
            }),
            Transform::from_xyz(x, height, if is_black { 0.5 } else { 0.85 }).with_scale(
                Vec3::new(
                    WHITE_KEY_WIDTH * if is_black { 0.58 } else { 0.96 },
                    0.24,
                    if is_black { 1.0 } else { 1.7 },
                ),
            ),
            Key {
                pitch,
                black: is_black,
                height,
                press: 0.0,
            },
            NotShadowCaster,
        ));
        if !is_black {
            let octave = pitch % 12 == 0;
            spawn_box(
                &mut commands,
                &cube,
                if octave { &grid } else { &fine_grid },
                Vec3::new(x, -0.07, -TRAIL_DEPTH * 0.5),
                Vec3::new(if octave { 0.025 } else { 0.01 }, 0.025, TRAIL_DEPTH),
            );
        }
    }
    for second in 0..=TRAIL_SECONDS {
        spawn_box(
            &mut commands,
            &cube,
            &grid,
            Vec3::new(0.0, -0.06, -(second as f32) * TRAIL_SPEED),
            Vec3::new(KEYBOARD_WIDTH, 0.025, 0.025),
        );
    }
    spawn_box(
        &mut commands,
        &cube,
        &playhead,
        Vec3::new(0.0, 0.04, 0.0),
        Vec3::new(KEYBOARD_WIDTH, 0.08, 0.09),
    );
    commands.insert_resource(RollAssets {
        cube,
        notes,
        active_notes,
        dim_notes,
        white_key: white,
        black_key: black,
    });
    commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: percent(50),
                top: percent(50),
                width: px(200),
                height: px(180),
                flex_direction: FlexDirection::Column,
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                display: Display::None,
                ..default()
            },
            UiTransform::from_xy(px(-100), px(-75)),
            GlobalZIndex(30),
            Pickable::IGNORE,
            StartMarker,
        ))
        .with_children(|parent| {
            parent.spawn((
                Text::new("▶"),
                TextFont {
                    font_size: 100.0.into(),
                    ..default()
                }
                .with_font(metadata_font.clone()),
                TextColor(Color::srgb(0.65, 1.0, 0.90)),
                Pickable::IGNORE,
                StartIcon,
            ));
            parent.spawn((
                Text::new("CLICK / TAP TO PLAY"),
                TextFont {
                    font_size: 16.0.into(),
                    ..default()
                },
                TextColor(Color::srgb(0.80, 1.0, 0.96)),
                Pickable::IGNORE,
            ));
        });
    commands
        .spawn(Node {
            position_type: PositionType::Absolute,
            left: px(24),
            bottom: px(24),
            flex_direction: FlexDirection::Column,
            row_gap: px(4.5),
            padding: UiRect::all(px(9)),
            max_width: percent(90),
            ..default()
        })
        .with_children(|parent| {
            parent.spawn((
                Text::new("nanodrive-theme.vgm"),
                TextFont {
                    font_size: 20.0.into(),
                    ..default()
                }
                .with_font(metadata_font.clone()),
                TextColor(Color::srgb(0.89, 1.0, 1.0)),
                TitleText,
            ));
            parent.spawn((
                Text::new(""),
                TextFont {
                    font_size: 13.0.into(),
                    ..default()
                }
                .with_font(metadata_font.clone()),
                TextColor(Color::srgb(0.89, 1.0, 1.0)),
                Node {
                    display: Display::None,
                    ..default()
                },
                ComposerText,
            ));
            parent.spawn((
                Text::new("0:00 / --:--"),
                TextFont {
                    font_size: 12.0.into(),
                    ..default()
                },
                TextColor(Color::srgb(0.60, 0.70, 0.76)),
                TimeText,
            ));
            parent.spawn((
                Text::new("Ready."),
                TextFont {
                    font_size: 11.25.into(),
                    ..default()
                }
                .with_font(metadata_font),
                TextColor(Color::srgb(0.80, 0.88, 0.92)),
                StatusText,
            ));
            parent.spawn((
                Text::new(""),
                TextFont {
                    font_size: 11.25.into(),
                    ..default()
                },
                TextColor(Color::WHITE),
                ActionText,
            ));
        });
}

/// Spawn a box mesh with the given dimensions, position, and material.
fn spawn_box(
    commands: &mut Commands,
    cube: &Handle<Mesh>,
    material: &Handle<StandardMaterial>,
    position: Vec3,
    size: Vec3,
) {
    commands.spawn((
        Mesh3d(cube.clone()),
        MeshMaterial3d(material.clone()),
        Transform::from_translation(position).with_scale(size),
        NotShadowCaster,
    ));
}

/// Decide whether playback is ready for the central start prompt.
fn show_start_prompt(state: SongState, controls: &Controls) -> bool {
    state == SongState::Ready
        && controls.enabled.get()
        && !controls.started.get()
        && !controls.loading_file.get()
}

/// Animate and show or hide the central start prompt.
fn update_start_prompt(
    player: NonSend<Player>,
    time: Res<Time>,
    mut marker: Query<&mut Node, With<StartMarker>>,
    mut icon: Query<&mut TextColor, With<StartIcon>>,
) {
    let visible = show_start_prompt(player.state, &player.controls);
    for mut node in &mut marker {
        node.display = if visible {
            Display::Flex
        } else {
            Display::None
        };
    }
    for mut color in &mut icon {
        let alpha = 0.85 + 0.15 * (time.elapsed_secs() * 2.0).sin();
        color.0 = Color::srgba(0.65, 1.0, 0.90, alpha);
    }
}

/// Publish the visible start prompt's logical-screen hit area.
fn update_start_bounds(
    player: NonSend<Player>,
    marker: Query<(&ComputedNode, &UiGlobalTransform), With<StartMarker>>,
) {
    let bounds = if show_start_prompt(player.state, &player.controls) {
        marker.single().ok().and_then(|(node, transform)| {
            let scale = node.inverse_scale_factor();
            let size = node.size() * scale;
            (size.x > 0.0 && size.y > 0.0)
                .then_some(Rect::from_center_size(transform.translation * scale, size))
        })
    } else {
        None
    };
    player.controls.start_bounds.set(bounds);
}

/// Match practice input against the focused lane's nearest note.
fn judge_practice(
    mut commands: Commands,
    player: NonSend<Player>,
    clock: Res<PlaybackClock>,
    keys: Res<ButtonInput<KeyCode>>,
    tap: Res<practice_button::PracticeTap>,
    mut practice: ResMut<PracticeState>,
    lanes: Res<LanePositions>,
    assets: Res<RollAssets>,
    feedback: Query<Entity, With<PracticeFeedback>>,
    fragments: Query<Entity, With<NoteFragment>>,
) {
    let lane = player.controls.mute.borrow().focused();
    let origin = player
        .origin_ready
        .load(Ordering::Acquire)
        .then(|| Arc::clone(&player.origin));
    let same_origin = match (&practice.origin, &origin) {
        (Some(previous), Some(current)) => Arc::ptr_eq(previous, current),
        (None, None) => true,
        _ => false,
    };
    let reset = lane != practice.lane || !same_origin;
    if reset {
        practice.lane = lane;
        practice.origin = origin;
        if same_origin {
            practice.judge.reset_input();
        } else {
            practice.judge = Judge::default();
            for entity in &fragments {
                commands.entity(entity).despawn();
            }
        }
        for entity in &feedback {
            commands.entity(entity).despawn();
        }
    }
    practice.judge.retain_notes(&player.notes);
    let (Some(lane), Some(origin)) = (lane, practice.origin.as_ref()) else {
        return;
    };
    if player.state != SongState::Playing || !player.controls.running.get() {
        return;
    }
    let origin = origin.load(Ordering::Relaxed);
    let now = clock.output_frames();
    let position = i64::from(now.wrapping_sub(origin) as i32);
    let direction = tap.pressed.then_some(Direction::Any).or_else(|| {
        [
            (KeyCode::KeyW, Direction::Any),
            (KeyCode::KeyA, Direction::Lower),
            (KeyCode::KeyS, Direction::Same),
            (KeyCode::KeyD, Direction::Higher),
        ]
        .into_iter()
        .find_map(|(key, direction)| keys.just_pressed(key).then_some(direction))
    });
    let Some(direction) = direction else {
        return;
    };
    if let Some((note, grade)) = practice.judge.press(
        &player.notes,
        lane,
        position,
        clock.sample_rate(),
        FIRST_PITCH..=LAST_PITCH,
        direction,
    ) {
        if !reset {
            for entity in &feedback {
                commands.entity(entity).despawn();
            }
        }
        spawn_note_fragments(
            &mut commands,
            &assets,
            note,
            now,
            origin,
            clock.sample_rate(),
            &lanes.0,
        );
        let label = match grade {
            Grade::Great => "GREAT",
            Grade::Perfect => "PERFECT",
        };
        commands.spawn((
            PracticeFeedback {
                pitch: note.pitch,
                lane: note.lane,
                lanes: note.lanes,
                age: 0.0,
                grade,
            },
            Text::new(label),
            TextLayout::justify(Justify::Center),
            TextFont {
                font_size: 30.0.into(),
                ..default()
            },
            TextColor(Color::NONE),
            TextShadow {
                offset: Vec2::splat(2.0),
                color: Color::NONE,
            },
            Node {
                position_type: PositionType::Absolute,
                width: px(160),
                display: Display::None,
                ..default()
            },
            UiTransform::from_scale(Vec2::splat(0.7)),
            Pickable::IGNORE,
            ZIndex(1),
        ));
    }
}

/// Create visual fragments when a practice note is hit.
fn spawn_note_fragments(
    commands: &mut Commands,
    assets: &RollAssets,
    note: &Note,
    now: u32,
    origin: u32,
    rate: u32,
    lanes: &lane_layout::LaneLayout,
) {
    let mut transform = note_transform(note, now, origin, rate).unwrap_or_else(|| {
        let lane_scale = 8.0 / f32::from(note.lanes.max(8));
        Transform::from_xyz(
            pitch_x(note.pitch),
            0.4 + f32::from(note.lane) * CHANNEL_HEIGHT * lane_scale,
            0.0,
        )
        .with_scale(Vec3::new(
            WHITE_KEY_WIDTH * 0.46,
            NOTE_HEIGHT * lane_scale,
            0.06,
        ))
    });
    transform.translation.y = lane_height(lanes.position(note.lane), note.lanes);
    let scale = transform.scale * 0.48;
    let material = assets.active_notes[note.lane as usize % assets.active_notes.len()].clone();
    for x in [-1.0, 1.0] {
        for y in [-1.0, 1.0] {
            for z in [-1.0, 1.0] {
                let offset = transform.scale * Vec3::new(x, y, z) * 0.25;
                let origin = transform.translation + offset;
                commands.spawn((
                    NoteFragment {
                        origin,
                        velocity: Vec3::new(x * 0.75, 0.75 + y * 0.3, z * 0.6),
                        rotation_speed: Vec3::new(y * 3.0, x * 3.5, z * 2.5),
                        scale,
                        age: 0.0,
                    },
                    Mesh3d(assets.cube.clone()),
                    MeshMaterial3d(material.clone()),
                    Transform::from_translation(origin).with_scale(scale),
                    NotShadowCaster,
                ));
            }
        }
    }
}

/// Animate and remove expired practice-note fragments.
fn animate_note_fragments(
    mut commands: Commands,
    time: Res<Time>,
    mut fragments: Query<(Entity, &mut NoteFragment, &mut Transform)>,
) {
    for (entity, mut fragment, mut transform) in &mut fragments {
        fragment.age += time.delta_secs();
        let progress = fragment.age / 0.75;
        if progress >= 1.0 {
            commands.entity(entity).despawn();
            continue;
        }
        let age = fragment.age;
        transform.translation =
            fragment.origin + fragment.velocity * age - Vec3::Y * 1.2 * age * age;
        transform.rotation = Quat::from_euler(
            EulerRot::XYZ,
            fragment.rotation_speed.x * age,
            fragment.rotation_speed.y * age,
            fragment.rotation_speed.z * age,
        );
        transform.scale = fragment.scale * (1.0 - progress);
    }
}

/// Animate and remove the visual feedback for a practice judgment.
fn animate_practice_feedback(
    mut commands: Commands,
    time: Res<Time>,
    lanes: Res<LanePositions>,
    camera: Query<(&Camera, &GlobalTransform), With<RollCamera>>,
    mut feedback: Query<(
        Entity,
        &mut PracticeFeedback,
        &mut Node,
        &mut TextColor,
        &mut TextShadow,
        &mut UiTransform,
    )>,
) {
    let Ok((camera, camera_transform)) = camera.single() else {
        return;
    };
    for (entity, mut feedback, mut node, mut color, mut shadow, mut transform) in &mut feedback {
        feedback.age += time.delta_secs();
        let progress = feedback.age / 1.05;
        if progress >= 1.0 {
            commands.entity(entity).despawn();
            continue;
        }
        let position = Vec3::new(
            pitch_x(feedback.pitch),
            lane_height(lanes.0.position(feedback.lane), feedback.lanes),
            0.0,
        );
        if let Ok(screen) = camera.world_to_viewport(camera_transform, position) {
            node.display = Display::Flex;
            node.left = px(screen.x - 80.0);
            node.top = px(screen.y + 24.0 - progress * 14.0);
            let alpha =
                (feedback.age / 0.08).min(1.0) * ((1.05 - feedback.age) / 0.38).clamp(0.0, 1.0);
            let [r, g, b] = match feedback.grade {
                Grade::Great => [0.25, 0.9, 1.0],
                Grade::Perfect => [1.0, 0.82, 0.2],
            };
            color.0 = Color::srgba(r, g, b, alpha);
            shadow.color = Color::srgba(0.0, 0.0, 0.0, 0.85 * alpha);
            let t = (feedback.age / 0.18).min(1.0) - 1.0;
            let scale = 0.7 + 0.3 * (1.0 + 2.70158 * t.powi(3) + 1.70158 * t.powi(2));
            transform.scale = Vec2::splat(scale);
        } else {
            node.display = Display::None;
        }
    }
}

/// Coordinate file loads, worker events, playlist transitions, and gain updates.
///
/// The UI consumes renderer events and analysis results without blocking.
/// Scheduled songs are presented when their decoder-frame origins are reached.
fn update_playback(
    mut commands: Commands,
    #[cfg(target_arch = "wasm32")] audio: NonSend<WebAudio>,
    mut player: NonSendMut<Player>,
    mut chipstream: ResMut<Chipstream>,
    clock: Res<PlaybackClock>,
    mut playback_events: MessageReader<PlaybackEvent>,
    time: Res<Time>,
    mut camera_motion: ResMut<CameraMotion>,
    mut title_text: Query<
        &mut Text,
        (
            With<TitleText>,
            Without<StatusText>,
            Without<ActionText>,
            Without<ComposerText>,
            Without<TimeText>,
        ),
    >,
    mut status_text: Query<
        &mut Text,
        (
            With<StatusText>,
            Without<TitleText>,
            Without<ActionText>,
            Without<ComposerText>,
            Without<TimeText>,
        ),
    >,
    mut action_text: Query<
        &mut Text,
        (
            With<ActionText>,
            Without<TitleText>,
            Without<StatusText>,
            Without<ComposerText>,
            Without<TimeText>,
        ),
    >,
    mut composer_text: Query<
        (&mut Text, &mut Node),
        (
            With<ComposerText>,
            Without<TitleText>,
            Without<StatusText>,
            Without<ActionText>,
            Without<TimeText>,
        ),
    >,
    mut time_text: Query<
        &mut Text,
        (
            With<TimeText>,
            Without<TitleText>,
            Without<StatusText>,
            Without<ActionText>,
            Without<ComposerText>,
        ),
    >,
) {
    if player.controls.dropped_files.borrow().is_some() {
        match cancel_background(&mut player) {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                fail(&mut player, error);
                return;
            }
        }
    }
    let dropped_files = player.controls.dropped_files.borrow_mut().take();
    if let Some(files) = dropped_files {
        {
            let mut gains = player.controls.gains.borrow_mut();
            gains.values.reset();
            gains.revision = gains.revision.wrapping_add(1);
            gains.layout_revision = gains.layout_revision.wrapping_add(1);
        }
        if let Err(error) = clear_next(&mut player, &chipstream) {
            fail(&mut player, error);
            return;
        }
        let (rom_files, files): (Vec<_>, Vec<_>) = files
            .into_iter()
            .partition(|file| file.name().eq_ignore_ascii_case(YM2608_ROM_NAME));
        if rom_files.len() > 1 {
            fail(
                &mut player,
                format!("Multiple {YM2608_ROM_NAME} files were dropped"),
            );
            return;
        }
        let (ymf278b_rom_files, files): (Vec<_>, Vec<_>) = files
            .into_iter()
            .partition(|file| file.name().eq_ignore_ascii_case(YMF278B_ROM_NAME));
        if ymf278b_rom_files.len() > 1 {
            fail(
                &mut player,
                format!("Multiple {YMF278B_ROM_NAME} files were dropped"),
            );
            return;
        }
        let (pdx_files, songs): (Vec<_>, Vec<_>) = files
            .into_iter()
            .partition(|file| dropped_file_kind(&file.name()) == Some(DroppedFileKind::Pdx));
        let Some(playlist) = Playlist::new(songs) else {
            fail(
                &mut player,
                "Drop at least one song file together with any PDX or ROM files".into(),
            );
            return;
        };
        let file = playlist.current().clone();
        player.title = file.name();
        player.composer = None;
        player.controls.has_next.set(playlist.has_next());
        player.playlist = Some(playlist);
        player.pdx_files = pdx_files;
        player.ym2608_rom_file = rom_files.into_iter().next();
        player.ymf278b_rom_file = ymf278b_rom_files.into_iter().next();
        player.auto_start = false;
        read_playlist_file(
            &player.controls,
            file,
            player.pdx_files.clone(),
            player.ym2608_rom_file.clone(),
            player.ymf278b_rom_file.clone(),
        );
        read_next_file(&mut player);
    }
    if player.controls.loading_file.get() && player.state != SongState::Loading {
        if matches!(player.state, SongState::Starting | SongState::Playing)
            && let Some(channel) = player.channel
            && let Err(error) = chipstream.stop(channel)
        {
            player.controls.loading_file.set(false);
            player
                .controls
                .file_generation
                .set(player.controls.file_generation.get().wrapping_add(1));
            fail(
                &mut player,
                format!("Could not stop previous song: {error}"),
            );
            return;
        }
        player.controls.running.set(false);
        player.controls.started.set(false);
        player.controls.ended.set(false);
        player.controls.start_requested.set(false);
        player.song = None;
        player.channel = None;
        player.gain_pending = None;
        player.analysis = None;
        player.end_frame = None;
        player.elapsed_frames = 0;
        player.render_finished = false;
        player.current_status = None;
        player.notes.clear();
        player.origin = Arc::new(AtomicU32::new(0));
        player.origin_ready = Arc::new(AtomicBool::new(false));
        if !player.auto_start {
            camera_motion.reset_for_load();
        }
        player.state = SongState::Loading;
    }
    let dropped = player.controls.dropped_file.borrow_mut().take();
    if let Some((name, result)) = dropped {
        player.controls.loading_file.set(false);
        player.name = name;
        player.title = player.name.clone();
        player.composer = None;
        match result
            .and_then(|song| {
                let header = song.header()?;
                set_gain_chips(&player.controls, &header)?;
                player.controls.mute.borrow_mut().set_song(&header)?;
                player.controls.mute_error.set(false);
                let metadata = display_metadata(&song, &player.name);
                Ok((song, metadata))
            })
            .and_then(|(song, metadata)| {
                start_analysis(Arc::clone(&song)).map(|analysis| (song, analysis, metadata))
            }) {
            Ok((song, analysis, metadata)) => {
                player.title = metadata.title;
                player.composer = metadata.composer;
                player.song = Some(song);
                player.analysis = Some(analysis);
                player.controls.error.borrow_mut().take();
                player.state = SongState::Ready;
            }
            Err(error) => {
                let name = &player.name;
                let error = format!("{name}: {error}");
                fail(&mut player, error);
            }
        }
    }
    let next_file = player.controls.next_file.borrow_mut().take();
    if let Some((name, result)) = next_file {
        player.next_loading = false;
        let next = result.and_then(|song| {
            let header = song.header()?;
            let metadata = display_metadata(&song, &name);
            let analysis = start_analysis(Arc::clone(&song))?;
            Ok(NextSong {
                name: name.clone(),
                title: metadata.title,
                composer: metadata.composer,
                song,
                header,
                analysis,
                notes: Vec::new(),
                has_pitched_chip: false,
                end_frame: None,
                policy: Arc::new(StandardChannelMute::default()),
                channel: None,
                prepared: false,
                origin: None,
                gain_revision: 0,
                gain_pending: None,
                render_finished: false,
                status: None,
                playlist_index: None,
            })
        });
        match next {
            Ok(next) => player.next = Some(next),
            Err(error) => player.next_error = Some(format!("{name}: {error}")),
        }
    }
    let background_update = player.background.as_ref().map(|background| {
        let messages = background.take_messages();
        let gains = player.controls.gains.borrow();
        (
            messages,
            background.set_gains(&gains.values, gains.revision),
        )
    });
    if let Some((messages, gain_result)) = background_update {
        let messages = match messages {
            Ok(messages) => messages,
            Err(error) => {
                fail(&mut player, error);
                return;
            }
        };
        for message in messages {
            match message {
                background::Message::Duration(channel, duration)
                    if player.channel == Some(channel) =>
                {
                    if let Some(analysis) = &mut player.analysis {
                        analysis.duration = Some(duration);
                    }
                }
                background::Message::Duration(_, _) => {}
                background::Message::Scheduled(item) => player.background_queue.push_back(item),
                background::Message::Error(error) => player.next_error = Some(error),
                background::Message::Complete => {}
            }
        }
        if let Err(error) = gain_result {
            fail(&mut player, error);
            return;
        }
    }
    if let Err(error) = prepare_background_next(&mut player) {
        player.next_error = Some(error);
    }
    if clock.sample_rate() != OUTPUT_RATE && player.state != SongState::Failed {
        fail(
            &mut player,
            "Piano roll sample rate does not match playback".into(),
        );
    }
    if let Some(analysis) = &mut player.analysis {
        poll_duration(analysis);
    }
    if let Some(result) = player
        .analysis
        .as_ref()
        .map(|analysis| analysis.results.try_recv())
    {
        match result {
            Ok(Ok(snapshot)) => {
                player.has_pitched_chip = snapshot.has_pitched_chip;
                player.end_frame = snapshot.end_frame;
                player.notes = snapshot.notes;
                if let Some(analysis) = &mut player.analysis {
                    analysis.pending = false;
                    analysis.ready = true;
                    analysis.done = snapshot.done;
                }
                if player.state != SongState::Failed {
                    player.controls.enabled.set(true);
                    if player.auto_start {
                        player.controls.running.set(true);
                        player.controls.started.set(true);
                        player.controls.start_requested.set(true);
                    }
                }
            }
            Ok(Err(error)) => {
                player.analysis = None;
                fail(&mut player, error);
            }
            Err(TryRecvError::Disconnected) => {
                player.analysis = None;
                fail(&mut player, "Piano roll analysis worker stopped".into());
            }
            Err(TryRecvError::Empty) => {}
        }
    }
    if let Some(next) = &mut player.next {
        if let Some(status) = &next.status {
            next.prepared = status.prepared.load(Ordering::Acquire);
            next.render_finished = status.finished.load(Ordering::Acquire);
        }
        poll_duration(&mut next.analysis);
        match next.analysis.results.try_recv() {
            Ok(Ok(snapshot)) => {
                next.has_pitched_chip = snapshot.has_pitched_chip;
                next.end_frame = snapshot.end_frame;
                next.notes = snapshot.notes;
                next.analysis.pending = false;
                next.analysis.ready = true;
                next.analysis.done = snapshot.done;
            }
            Ok(Err(error)) => player.next_error = Some(format!("{}: {error}", next.name)),
            Err(TryRecvError::Disconnected) => {
                player.next_error =
                    Some(format!("{}: Piano roll analysis worker stopped", next.name));
            }
            Err(TryRecvError::Empty) => {}
        }
    }
    if player.controls.start_requested.replace(false)
        && matches!(player.state, SongState::Ready | SongState::Finished)
    {
        let Some(song) = player.song.clone() else {
            fail(&mut player, "Song data is unavailable".into());
            return;
        };
        if player.state == SongState::Finished {
            player.controls.mute.borrow_mut().restart();
        }
        let background = if player.playlist.as_ref().is_some_and(Playlist::has_next) {
            if let Err(error) = clear_next(&mut player, &chipstream) {
                fail(&mut player, error);
                return;
            }
            let controller = chipstream.song_controller();
            let events = match controller.subscribe() {
                Ok(events) => events,
                Err(error) => {
                    fail(
                        &mut player,
                        format!("Could not subscribe to playback: {error}"),
                    );
                    return;
                }
            };
            Some((controller, events))
        } else {
            None
        };
        player.origin_ready.store(false, Ordering::Release);
        let origin = player.origin.clone();
        let origin_ready = player.origin_ready.clone();
        let (gains, gain_revision) = {
            let gains = player.controls.gains.borrow();
            (gains.values.clone(), gains.revision)
        };
        let song_gain = gains.song_gain();
        let background_gains = gains.clone();
        let background_song = Arc::clone(&song);
        let policy = player.controls.mute.borrow().policy();
        let factory_policy = Arc::clone(&policy);
        let song = match song.chip_song() {
            Ok(song) => song,
            Err(error) => {
                fail(&mut player, error);
                return;
            }
        };
        let result = chipstream.play_configured_with_factories(
            &song,
            song_gain,
            move |factories| mute::register_factories(factories, factory_policy),
            move |sequencer| {
                sequencer.set_channel_mute(Some(policy));
                gain::apply(sequencer, &gains)?;
                origin.store(sequencer.output_frame(), Ordering::Relaxed);
                origin_ready.store(true, Ordering::Release);
                Ok(())
            },
        );
        match result {
            Ok(channel) => {
                if let Some((controller, events)) = background {
                    let count = player
                        .playlist
                        .as_ref()
                        .expect("background playback has a playlist")
                        .remaining()
                        .len();
                    match Background::start(
                        controller,
                        events,
                        channel,
                        background_song,
                        player
                            .playlist
                            .as_ref()
                            .expect("playlist was checked")
                            .index(),
                        count,
                        clock.counter(),
                        background_gains,
                        gain_revision,
                    ) {
                        Ok((background, requests, files)) => {
                            start_background_loader(&player, requests, files);
                            player.background = Some(background);
                        }
                        Err(error) => {
                            if let Err(stop_error) = chipstream.stop(channel) {
                                fail(
                                    &mut player,
                                    format!("{error}; Could not stop song: {stop_error}"),
                                );
                            } else {
                                fail(&mut player, error);
                            }
                            return;
                        }
                    }
                }
                if !player.auto_start {
                    camera_motion.reset_for_start(
                        (time.elapsed().as_nanos() as u32) ^ clock.output_frames(),
                    );
                }
                player.auto_start = false;
                player.channel = Some(channel);
                player.elapsed_frames = 0;
                player.render_finished = false;
                player.gain_revision = gain_revision;
                player.gain_pending = None;
                player.state = SongState::Starting;
            }
            Err(error) => fail(&mut player, format!("Could not start song: {error}")),
        }
    }
    if matches!(player.state, SongState::Starting | SongState::Playing)
        && player.origin_ready.load(Ordering::Acquire)
    {
        let origin = player.origin.load(Ordering::Relaxed);
        let relative = clock.output_frames().wrapping_sub(origin) as i32;
        let position = relative.max(0) as u32;
        if let Some(analysis) = &mut player.analysis
            && analysis.ready
            && !analysis.pending
            && !analysis.done
            && position.saturating_sub(analysis.requested) >= OUTPUT_RATE / 4
        {
            match analysis.requests.send(position) {
                Ok(()) => {
                    analysis.requested = position;
                    analysis.pending = true;
                }
                Err(error) => fail(
                    &mut player,
                    format!("Could not request piano roll analysis: {error}"),
                ),
            }
        }
    }

    if matches!(player.state, SongState::Starting | SongState::Playing)
        && player.background.is_none()
        && player.origin_ready.load(Ordering::Acquire)
        && player.next_error.is_none()
        && let Some(end_frame) = player.known_end_frame()
        && let Some(next) = &player.next
        && next.analysis.ready
        && next.channel.is_none()
    {
        let frame = player
            .origin
            .load(Ordering::Relaxed)
            .wrapping_add(end_frame)
            .wrapping_add(PLAYLIST_GAP_FRAMES);
        let (values, revision) = {
            let gains = player.controls.gains.borrow();
            (gains.values.clone(), gains.revision)
        };
        let song_gain = values.song_gain();
        let next = player.next.as_mut().expect("next song was checked");
        let policy = Arc::clone(&next.policy);
        let factory_policy = Arc::clone(&policy);
        let result = next.song.chip_song().and_then(|song| {
            chipstream
                .schedule_configured_with_factories(
                    &song,
                    song_gain,
                    frame,
                    move |factories| mute::register_factories(factories, factory_policy),
                    move |sequencer| {
                        sequencer.set_channel_mute(Some(policy));
                        gain::apply(sequencer, &values)?;
                        Ok(())
                    },
                )
                .map_err(|error| error.to_string())
        });
        match result {
            Ok(channel) => {
                next.channel = Some(channel);
                next.origin = Some(frame);
                next.gain_revision = revision;
            }
            Err(error) => {
                player.next_error = Some(format!("{}: Could not schedule song: {error}", next.name))
            }
        }
    }

    for event in playback_events.read() {
        match event {
            PlaybackEvent::Started { channel, .. } if Some(*channel) == player.channel => {
                player.state = SongState::Playing;
            }
            PlaybackEvent::Finished(channel) if Some(*channel) == player.channel => {
                player.render_finished = true;
            }
            PlaybackEvent::Scheduled(channel)
                if player
                    .next
                    .as_ref()
                    .is_some_and(|next| next.channel == Some(*channel)) =>
            {
                player.next.as_mut().expect("matched next song").prepared = true;
            }
            PlaybackEvent::Finished(channel)
                if player
                    .next
                    .as_ref()
                    .is_some_and(|next| next.channel == Some(*channel)) =>
            {
                player
                    .next
                    .as_mut()
                    .expect("matched next song")
                    .render_finished = true;
            }
            PlaybackEvent::Error {
                channel: Some(channel),
                operation: Some(SongOperation::SetGain),
                message,
            } if message == "song channel is not playing"
                && ((Some(*channel) == player.channel && player.render_finished)
                    || player.next.as_ref().is_some_and(|next| {
                        next.channel == Some(*channel) && next.render_finished
                    })) => {}
            PlaybackEvent::Error {
                channel: Some(channel),
                message,
                ..
            } if player
                .next
                .as_ref()
                .is_some_and(|next| next.channel == Some(*channel)) =>
            {
                let next = player.next.as_mut().expect("matched next song");
                next.render_finished = true;
                player.next_error = Some(format!("{}: Playback error: {message}", next.name));
            }
            PlaybackEvent::SequencerOperationFinished {
                channel,
                operation,
                result,
            } if Some(*channel) == player.channel
                && player
                    .gain_pending
                    .is_some_and(|(pending, _)| pending == *operation) =>
            {
                let (_, revision) = player.gain_pending.take().expect("matched pending gain");
                player.gain_revision = revision;
                if let Err(error) = result {
                    let error = format!("Could not apply chip gain: {error}");
                    report_error(&error);
                    *player.controls.error.borrow_mut() = Some(error);
                }
            }
            PlaybackEvent::SequencerOperationFinished {
                channel,
                operation,
                result,
            } if player.next.as_ref().is_some_and(|next| {
                next.channel == Some(*channel)
                    && next
                        .gain_pending
                        .is_some_and(|(pending, _)| pending == *operation)
            }) =>
            {
                let next = player.next.as_mut().expect("matched next song");
                let (_, revision) = next.gain_pending.take().expect("matched pending gain");
                next.gain_revision = revision;
                if let Err(error) = result {
                    player.next_error =
                        Some(format!("{}: Could not apply chip gain: {error}", next.name));
                }
            }
            PlaybackEvent::Error {
                channel, message, ..
            } if channel.is_none() || *channel == player.channel => {
                fail(&mut player, format!("Playback error: {message}"));
            }
            _ => {}
        }
    }
    if let Some(status) = &player.current_status {
        player.render_finished = status.finished.load(Ordering::Acquire);
    }
    loop {
        let has_next = player.playlist.as_ref().is_some_and(Playlist::has_next);
        if !matches!(player.state, SongState::Starting | SongState::Playing)
            || !player.origin_ready.load(Ordering::Acquire)
            || !playlist::reached_boundary(
                clock.output_frames(),
                player.origin.load(Ordering::Relaxed),
                player.end_frame,
                player
                    .analysis
                    .as_ref()
                    .and_then(|analysis| analysis.duration),
                if has_next { PLAYLIST_GAP_FRAMES } else { 0 },
            )
        {
            break;
        }
        if has_next {
            if player.next_error.is_some() {
                match cancel_background(&mut player) {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(error) => {
                        fail(&mut player, error);
                        break;
                    }
                }
            }
            if let Some(error) = player.next_error.take() {
                if let Err(cancel_error) = clear_next(&mut player, &chipstream) {
                    fail(&mut player, format!("{error}; {cancel_error}"));
                } else {
                    fail(&mut player, error);
                }
                break;
            } else if !player.render_finished {
                if player.background.is_none() {
                    fail(
                        &mut player,
                        "Current song did not finish at its expected boundary".into(),
                    );
                }
                break;
            } else if player.next.as_ref().is_some_and(|next| next.prepared) {
                let next = player.next.take().expect("next song was checked");
                if let Err(error) = set_gain_chips(&player.controls, &next.header).and_then(|()| {
                    player
                        .controls
                        .mute
                        .borrow_mut()
                        .set_song_with_policy(&next.header, Arc::clone(&next.policy))
                }) {
                    fail(&mut player, error);
                    return;
                }
                for (_, entity) in player.entities.drain() {
                    commands.entity(entity).despawn();
                }
                let playlist = player.playlist.as_mut().expect("next song has a playlist");
                let advanced = if let Some(index) = next.playlist_index {
                    playlist.advance_to(index)
                } else {
                    playlist.advance()
                };
                if advanced.is_none() {
                    fail(&mut player, "Playlist order changed unexpectedly".into());
                    return;
                }
                player
                    .controls
                    .has_next
                    .set(player.playlist.as_ref().is_some_and(Playlist::has_next));
                player.name = next.name;
                player.title = next.title;
                player.composer = next.composer;
                player.song = Some(next.song);
                player.analysis = Some(next.analysis);
                player.notes = next.notes;
                player.has_pitched_chip = next.has_pitched_chip;
                player.end_frame = next.end_frame;
                player.elapsed_frames = 0;
                player.channel = next.channel;
                player.origin = Arc::new(AtomicU32::new(
                    next.origin.expect("scheduled song has an origin"),
                ));
                player.origin_ready = Arc::new(AtomicBool::new(true));
                player.gain_revision = next.gain_revision;
                player.gain_pending = next.gain_pending;
                player.render_finished = next.render_finished;
                player.current_status = next.status;
                player.state = SongState::Playing;
                player.controls.ended.set(false);
                player.controls.mute_error.set(false);
                if player.background.is_some() {
                    if let Err(error) = prepare_background_next(&mut player) {
                        player.next_error = Some(error);
                    }
                } else {
                    read_next_file(&mut player);
                }
            } else {
                if player.background.is_none() {
                    fail(
                        &mut player,
                        "Next song was not prepared before its scheduled start".into(),
                    );
                }
                break;
            }
        } else if player.render_finished {
            match cancel_background(&mut player) {
                Ok(true) => {}
                Ok(false) => break,
                Err(error) => {
                    fail(&mut player, error);
                    break;
                }
            }
            player.controls.enabled.set(false);
            player.origin_ready.store(false, Ordering::Release);
            player.notes.clear();
            player.state = SongState::Finished;
            player.controls.ended.set(true);
            let first = player.playlist.as_mut().and_then(Playlist::rewind).cloned();
            if let Some(first) = first {
                if let Err(error) = clear_next(&mut player, &chipstream) {
                    fail(&mut player, error);
                    return;
                }
                player.controls.has_next.set(true);
                player.controls.next_requested.set(false);
                player.auto_start = false;
                player.title = first.name();
                player.composer = None;
                read_playlist_file(
                    &player.controls,
                    first,
                    player.pdx_files.clone(),
                    player.ym2608_rom_file.clone(),
                    player.ymf278b_rom_file.clone(),
                );
                read_next_file(&mut player);
            } else {
                let Some(song) = player.song.clone() else {
                    fail(&mut player, "Song data is unavailable".into());
                    return;
                };
                match start_analysis(song) {
                    Ok(analysis) => player.analysis = Some(analysis),
                    Err(error) => {
                        fail(&mut player, error);
                        return;
                    }
                }
            }
            break;
        } else {
            break;
        }
    }
    if player.controls.next_requested.get() {
        if player.background.is_some()
            && player.next.as_ref().is_some_and(|next| {
                next.origin
                    .is_some_and(|origin| clock.output_frames().wrapping_sub(origin) as i32 >= 0)
            })
        {
            return;
        }
        match cancel_background(&mut player) {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                fail(&mut player, error);
                return;
            }
        }
        player.controls.next_requested.set(false);
        if let Err(error) = clear_next(&mut player, &chipstream) {
            fail(&mut player, error);
            return;
        }
        advance_playlist(&mut player, true);
        read_next_file(&mut player);
    }
    if player.state == SongState::Playing
        && !player.render_finished
        && player.gain_pending.is_none()
    {
        let changed = {
            let gains = player.controls.gains.borrow();
            (gains.revision != player.gain_revision).then(|| (gains.values.clone(), gains.revision))
        };
        if let Some((values, revision)) = changed
            && let Some(channel) = player.channel
        {
            match queue_song_gain(&mut chipstream, channel, values) {
                Ok(operation) => player.gain_pending = Some((operation, revision)),
                Err(ControlError::QueueFull) => {}
                Err(error) => {
                    player.gain_revision = revision;
                    let error = format!("Could not queue chip gain: {error}");
                    report_error(&error);
                    *player.controls.error.borrow_mut() = Some(error);
                }
            }
        }
    }
    let next_gain = player.next.as_ref().and_then(|next| {
        let gains = player.controls.gains.borrow();
        (next.prepared
            && !next.render_finished
            && next.gain_pending.is_none()
            && gains.revision != next.gain_revision)
            .then(|| {
                (
                    next.channel.expect("prepared song has a channel"),
                    gains.values.clone(),
                    gains.revision,
                )
            })
    });
    if let Some((channel, values, revision)) = next_gain {
        match queue_song_gain(&mut chipstream, channel, values) {
            Ok(operation) => {
                player
                    .next
                    .as_mut()
                    .expect("next song was checked")
                    .gain_pending = Some((operation, revision))
            }
            Err(ControlError::QueueFull) => {}
            Err(error) => {
                player.next_error = Some(format!("Could not queue next song gain: {error}"))
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    if let Some(error) = audio.try_error() {
        fail(&mut player, error);
    }
    if player.state == SongState::Failed {
        match cancel_background(&mut player) {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                report_error(&error);
                return;
            }
        }
        let mut errors = Vec::new();
        if let Err(error) = clear_next(&mut player, &chipstream) {
            errors.push(error);
        }
        if let Some(channel) = player.channel.take()
            && !player.render_finished
            && let Err(error) = chipstream.stop(channel)
        {
            errors.push(format!("Could not stop current song: {error}"));
        }
        if !errors.is_empty() {
            let error = errors.join("; ");
            report_error(&error);
            let mut current = player.controls.error.borrow_mut();
            *current = Some(match current.take() {
                Some(previous) => format!("{previous}; {error}"),
                None => error,
            });
        }
    }
    if !player.controls.mute_error.get() {
        let result = player.controls.mute.borrow_mut().render(false);
        if let Err(error) = result {
            player.controls.mute_error.set(true);
            report_error(&error);
            *player.controls.error.borrow_mut() = Some(error);
        }
    }
    if matches!(
        player.state,
        SongState::Starting | SongState::Playing | SongState::Finished
    ) && player.origin_ready.load(Ordering::Acquire)
    {
        player.elapsed_frames = time_display::position_frames(
            clock.output_frames(),
            player.origin.load(Ordering::Relaxed),
            player.known_end_frame(),
        );
    }
    let error = player.controls.error.borrow();
    let status = if let Some(error) = error.as_deref() {
        format!("Error: {error}")
    } else if player
        .analysis
        .as_ref()
        .is_some_and(|analysis| !analysis.ready)
    {
        "Preparing piano roll...".into()
    } else {
        match player.state {
            SongState::Ready if !player.has_pitched_chip => {
                "Ready. No pitched chips to display.".into()
            }
            SongState::Ready => "Ready.".into(),
            SongState::Loading => "Loading file...".into(),
            SongState::Starting => "Starting playback...".into(),
            SongState::Playing if !player.controls.running.get() => "Paused.".into(),
            SongState::Playing if !player.has_pitched_chip => {
                format!("Playing {} / No pitched chips to display", player.name)
            }
            SongState::Playing => format!("Playing {}", player.name),
            SongState::Finished => "Finished.".into(),
            SongState::Failed => "Playback stopped.".into(),
        }
    };
    for mut text in &mut title_text {
        if text.0 != player.title {
            text.0.clone_from(&player.title);
        }
    }
    for (mut text, mut node) in &mut composer_text {
        if let Some(composer) = &player.composer {
            let label = format!("Composer: {composer}");
            if text.0 != label {
                text.0 = label;
            }
            node.display = Display::Flex;
        } else {
            node.display = Display::None;
        }
    }
    let playlist_position = player.playlist.as_ref().map(Playlist::position);
    let time_label = time_display::label(
        player.elapsed_frames,
        player.known_end_frame(),
        clock.sample_rate(),
        playlist_position.as_deref(),
    );
    for mut text in &mut time_text {
        if text.0 != time_label {
            text.0.clone_from(&time_label);
        }
    }
    for mut text in &mut status_text {
        if text.0 != status {
            text.0.clone_from(&status);
        }
    }
    let action = match player.state {
        SongState::Failed => "DROP A VGM, VGZ, MDX, XGM, OR S98 FILE",
        SongState::Loading => "LOADING",
        _ if player
            .analysis
            .as_ref()
            .is_some_and(|analysis| !analysis.ready) =>
        {
            "PREPARING"
        }
        #[cfg(not(target_arch = "wasm32"))]
        SongState::Finished => {
            "PLAY AGAIN  /  Click or press Space  /  Drop VGM, VGZ, MDX, XGM, or S98"
        }
        #[cfg(target_arch = "wasm32")]
        SongState::Finished => {
            "PLAY AGAIN  /  Click, tap, or press Space  /  Drop VGM, VGZ, MDX, XGM, or S98"
        }
        _ if player.controls.running.get() => "PAUSE  /  Press Space",
        #[cfg(target_arch = "wasm32")]
        _ if player.controls.started.get() => "RESUME  /  Click, tap, or press Space",
        #[cfg(not(target_arch = "wasm32"))]
        _ if player.controls.started.get() => "RESUME  /  Click or press Space",
        #[cfg(target_arch = "wasm32")]
        _ => "PLAY  /  Click, tap, or press Space  /  Drop VGM, VGZ, MDX, XGM, or S98",
        #[cfg(not(target_arch = "wasm32"))]
        _ => "PLAY  /  Click or press Space  /  Drop VGM, VGZ, MDX, XGM, or S98",
    };
    let action = if player.controls.has_next.get() {
        format!("{action}  /  Right: Next")
    } else {
        action.to_owned()
    };
    for mut text in &mut action_text {
        if text.0 != action {
            text.0.clone_from(&action);
        }
    }
}

/// Report a fatal player error and disable playback controls.
fn fail(player: &mut Player, error: String) {
    report_error(&error);
    *player.controls.error.borrow_mut() = Some(error);
    player.state = SongState::Failed;
    player.auto_start = false;
    player.controls.running.set(false);
    player.controls.enabled.set(false);
}

/// Choose the decoder timeline or a zero-origin preview before playback.
fn roll_timeline(state: SongState, now: u32, origin: Option<u32>) -> Option<(u32, u32)> {
    if let Some(origin) = origin {
        Some((now, origin))
    } else if matches!(
        state,
        SongState::Ready | SongState::Starting | SongState::Finished
    ) {
        Some((0, 0))
    } else {
        None
    }
}

/// Animate lane ordering toward the selected practice voice.
fn update_lane_positions(
    player: NonSend<Player>,
    time: Res<Time>,
    mut lanes: ResMut<LanePositions>,
) {
    let count = player
        .notes
        .first()
        .map_or_else(|| lanes.0.len(), |note| usize::from(note.lanes));
    lanes.0.update(
        count,
        player.controls.mute.borrow().focused(),
        time.delta_secs(),
    );
}

/// Synchronize note entities with the currently visible playback window.
fn draw_roll(
    mut commands: Commands,
    mut player: NonSendMut<Player>,
    clock: Res<PlaybackClock>,
    assets: Res<RollAssets>,
    practice: Res<PracticeState>,
    lanes: Res<LanePositions>,
    mut note_entities: Query<(&mut Transform, &mut MeshMaterial3d<StandardMaterial>)>,
) {
    let now = clock.output_frames();
    let rate = clock.sample_rate();
    let focused = player.controls.mute.borrow().focused();
    let mut visible = HashSet::new();
    let ready = player.origin_ready.load(Ordering::Acquire);
    let origin = player.origin.load(Ordering::Relaxed);
    let timeline = roll_timeline(player.state, now, ready.then_some(origin));
    let mut notes: Vec<_> = player
        .notes
        .iter()
        .filter_map(|note| {
            let (now, origin) = timeline?;
            note_transform(note, now, origin, rate).map(|mut transform| {
                transform.translation.y = lane_height(lanes.0.position(note.lane), note.lanes);
                (false, note.clone(), transform, origin)
            })
        })
        .collect();
    if ready
        && let Some(end_frame) = player.known_end_frame()
        && let Some(next) = &player.next
        && player.next_error.is_none()
    {
        let next_origin = origin
            .wrapping_add(end_frame)
            .wrapping_add(PLAYLIST_GAP_FRAMES);
        notes.extend(next.notes.iter().filter_map(|note| {
            note_transform(note, now, next_origin, rate)
                .map(|transform| (true, note.clone(), transform, next_origin))
        }));
    }
    for (is_next, note, transform, note_origin) in &notes {
        if !(FIRST_PITCH..=LAST_PITCH).contains(&note.pitch)
            || (!is_next && practice.judge.is_hit(note.id))
        {
            continue;
        }
        let id = (*is_next, note.id);
        visible.insert(id);
        let dimmed = !is_next && focused.is_some_and(|lane| lane != note.lane);
        let materials = if dimmed {
            &assets.dim_notes
        } else if ready && note_is_active(note, now, *note_origin) {
            &assets.active_notes
        } else {
            &assets.notes
        };
        let desired = &materials[note.lane as usize % materials.len()];
        if let Some(&entity) = player.entities.get(&id) {
            if let Ok((mut existing, mut material)) = note_entities.get_mut(entity) {
                *existing = *transform;
                if &material.0 != desired {
                    material.0 = desired.clone();
                    if dimmed {
                        commands.entity(entity).insert(NotShadowCaster);
                    } else {
                        commands.entity(entity).remove::<NotShadowCaster>();
                    }
                }
            }
        } else {
            let mut entity = commands.spawn((
                Mesh3d(assets.cube.clone()),
                MeshMaterial3d(desired.clone()),
                *transform,
            ));
            if dimmed {
                entity.insert(NotShadowCaster);
            }
            player.entities.insert(id, entity.id());
        }
    }
    player.entities.retain(|id, entity| {
        if visible.contains(id) {
            true
        } else {
            commands.entity(*entity).despawn();
            false
        }
    });
}

/// Convert an interpolated lane position to a height in world coordinates.
fn lane_height(lane: f32, lanes: u16) -> f32 {
    0.4 + lane * CHANNEL_HEIGHT * (8.0 / f32::from(lanes.max(8)))
}

/// Map the visible portion of a note to piano-roll geometry.
fn note_transform(note: &Note, now: u32, origin: u32, rate: u32) -> Option<Transform> {
    let (start, end) = future_offsets(note, now, origin, rate * TRAIL_SECONDS)?;
    let start = start as f32 / rate as f32;
    let end = end as f32 / rate as f32;
    let appear = ((TRAIL_SECONDS as f32 - start) / NOTE_APPEAR_SECONDS).clamp(0.0, 1.0);
    if appear <= 0.0 {
        return None;
    }
    let size = appear * appear * (3.0 - 2.0 * appear);
    let length = ((end - start) * TRAIL_SPEED).max(0.06);
    let lane_scale = 8.0 / f32::from(note.lanes.max(8));
    Some(
        Transform::from_xyz(
            pitch_x(note.pitch),
            lane_height(f32::from(note.lane), note.lanes),
            -(start + end) * TRAIL_SPEED * 0.5,
        )
        .with_scale(Vec3::new(
            WHITE_KEY_WIDTH * 0.46 * size,
            NOTE_HEIGHT * lane_scale * size,
            length,
        )),
    )
}

/// Color and animate keys corresponding to currently active preview notes.
fn update_keys(
    player: NonSend<Player>,
    clock: Res<PlaybackClock>,
    time: Res<Time>,
    assets: Res<RollAssets>,
    mut keys: Query<(
        &mut Key,
        &mut Transform,
        &mut MeshMaterial3d<StandardMaterial>,
    )>,
) {
    let active = if player.origin_ready.load(Ordering::Acquire) {
        key_channels(
            &player.notes,
            clock.output_frames(),
            player.origin.load(Ordering::Relaxed),
            player.controls.mute.borrow().focused(),
        )
    } else {
        [None; 256]
    };
    for (mut key, mut transform, mut material) in &mut keys {
        let channel = active[key.pitch as usize];
        let desired = match channel {
            Some(channel) => &assets.notes[channel as usize % assets.notes.len()],
            None if key.black => &assets.black_key,
            None => &assets.white_key,
        };
        animate_key(
            &mut key,
            &mut transform,
            channel.is_some(),
            time.delta_secs(),
        );
        if &material.0 != desired {
            material.0 = desired.clone();
        }
    }
}

/// Smoothly press or release a piano key around its back edge.
fn animate_key(key: &mut Key, transform: &mut Transform, pressed: bool, delta: f32) {
    let press = if pressed {
        (key.press + delta / KEY_PRESS_SECONDS).min(1.0)
    } else {
        (key.press - delta / KEY_RELEASE_SECONDS).max(0.0)
    };
    if press == key.press {
        return;
    }
    key.press = press;
    let angle = KEY_PRESS_ANGLE * press * press * (3.0 - 2.0 * press);
    let center = if key.black { 0.5 } else { 0.85 };
    transform.translation.y = key.height - center * angle.sin();
    transform.translation.z = center * angle.cos();
    transform.rotation = Quat::from_rotation_x(angle);
}

/// Return whether a MIDI pitch belongs to a black key.
fn is_black_key(pitch: u8) -> bool {
    matches!(pitch % 12, 1 | 3 | 6 | 8 | 10)
}

/// Count white keys before a MIDI pitch from the start of the MIDI range.
fn white_keys_before(pitch: u8) -> i32 {
    const BEFORE: [i32; 12] = [0, 1, 1, 2, 2, 3, 4, 4, 5, 5, 6, 6];
    i32::from(pitch / 12) * 7 + BEFORE[usize::from(pitch % 12)]
}

/// Compute the horizontal world coordinate of a piano key.
fn pitch_x(pitch: u8) -> f32 {
    let index = (white_keys_before(pitch) - white_keys_before(FIRST_PITCH)) as f32
        - if is_black_key(pitch) { 0.5 } else { 0.0 };
    (index - (WHITE_KEY_COUNT - 1) as f32 * 0.5) * WHITE_KEY_WIDTH
}

#[cfg(test)]
mod tests {
    use super::*;
    use chipstream_web::piano_roll::Preview;

    #[test]
    fn start_prompt_only_appears_for_a_ready_unstarted_song() {
        let controls = Controls::default();
        assert!(!show_start_prompt(SongState::Ready, &controls));
        controls.enabled.set(true);
        assert!(show_start_prompt(SongState::Ready, &controls));
        controls.loading_file.set(true);
        assert!(!show_start_prompt(SongState::Ready, &controls));
        controls.loading_file.set(false);
        controls.started.set(true);
        assert!(!show_start_prompt(SongState::Ready, &controls));
        controls.started.set(false);
        assert!(!show_start_prompt(SongState::Playing, &controls));
        assert!(!show_start_prompt(SongState::Finished, &controls));
        assert!(!show_start_prompt(SongState::Failed, &controls));
    }

    #[test]
    fn bundled_song_can_be_analyzed() {
        let song = load_song(SONG).unwrap();
        assert!(song.starts_with(b"Vgm "));
        let mut preview = Preview::new(&song, OUTPUT_RATE).unwrap();
        let snapshot = preview.scan(0, OUTPUT_RATE * TRAIL_SECONDS).unwrap();
        assert!(!snapshot.notes.is_empty());
        assert!(load_song(b"invalid gzip").is_err());
    }

    #[test]
    fn dropped_song_accepts_vgm_and_rejects_invalid_data() {
        let raw = include_bytes!("../assets/vgm/nanodrive-theme.vgm");
        assert_eq!(load_song(raw).unwrap().as_ref(), raw);
        assert!(load_song(b"not a VGM").is_err());
        assert!(load_song(b"\x1f\x8bnot gzip").is_err());
    }

    #[test]
    fn active_notes_match_pressed_key_timing_independently() {
        let origin = u32::MAX - 2;
        let mut note = Note {
            id: 0,
            pitch: 60,
            previous_pitch: None,
            channel: 1,
            lane: 1,
            lanes: 8,
            start: 5,
            end: Some(10),
        };
        let later = Note {
            id: 1,
            start: 8,
            end: Some(12),
            ..note.clone()
        };
        assert!(!note_is_active(&note, origin.wrapping_sub(1), origin));
        assert!(!note_is_active(&note, origin.wrapping_add(4), origin));
        assert!(note_is_active(&note, origin.wrapping_add(5), origin));
        assert!(!note_is_active(&later, origin.wrapping_add(5), origin));
        assert!(note_is_active(&note, origin.wrapping_add(9), origin));
        assert!(note_is_active(&later, origin.wrapping_add(9), origin));
        assert!(!note_is_active(&note, origin.wrapping_add(10), origin));
        assert!(note_is_active(&later, origin.wrapping_add(10), origin));
        note.end = None;
        assert!(!note_is_active(&note, origin.wrapping_add(6), origin));
    }

    #[test]
    fn keys_pivot_and_return_smoothly() {
        for black in [false, true] {
            let center = if black { 0.5 } else { 0.85 };
            let height = if black { 0.30 } else { 0.12 };
            let mut key = Key {
                pitch: 60,
                black,
                height,
                press: 0.0,
            };
            let mut transform = Transform::from_xyz(0.0, height, center);

            animate_key(&mut key, &mut transform, true, KEY_PRESS_SECONDS * 0.5);
            assert!((key.press - 0.5).abs() < 0.0001);
            animate_key(&mut key, &mut transform, false, KEY_RELEASE_SECONDS * 0.25);
            assert!((key.press - 0.25).abs() < 0.0001);
            animate_key(&mut key, &mut transform, true, KEY_PRESS_SECONDS);
            assert_eq!(key.press, 1.0);
            let rear = transform.translation + transform.rotation * Vec3::new(0.0, 0.0, -center);
            let front = transform.translation + transform.rotation * Vec3::new(0.0, 0.0, center);
            assert!((rear - Vec3::new(0.0, height, 0.0)).length() < 0.0001);
            assert!(height - front.y > center * 0.2);

            animate_key(&mut key, &mut transform, false, KEY_RELEASE_SECONDS);
            assert_eq!(key.press, 0.0);
            assert!((transform.translation - Vec3::new(0.0, height, center)).length() < 0.0001);
            assert_eq!(transform.rotation, Quat::IDENTITY);
        }
    }

    #[test]
    fn roll_previews_the_start_until_the_playback_origin_is_ready() {
        assert_eq!(roll_timeline(SongState::Ready, 123, None), Some((0, 0)));
        assert_eq!(roll_timeline(SongState::Starting, 456, None), Some((0, 0)));
        assert_eq!(roll_timeline(SongState::Finished, 789, None), Some((0, 0)));
        assert_eq!(
            roll_timeline(SongState::Starting, 456, Some(500)),
            Some((456, 500))
        );
        assert_eq!(roll_timeline(SongState::Loading, 123, None), None);
        assert_eq!(roll_timeline(SongState::Failed, 123, None), None);
    }

    #[test]
    fn incoming_notes_cover_eight_seconds() {
        let rate = 48_000;
        let mut note = Note {
            id: 0,
            pitch: 60,
            previous_pitch: None,
            channel: 0,
            lane: 0,
            lanes: 8,
            start: 7 * rate,
            end: Some(9 * rate),
        };
        let transform = note_transform(&note, 0, 0, rate).unwrap();
        assert!((transform.scale.z - TRAIL_SPEED).abs() < 0.0001);
        assert!((transform.translation.z - transform.scale.z * 0.5 + TRAIL_DEPTH).abs() < 0.0001);
        note.start = 8 * rate + 1;
        assert!(note_transform(&note, 0, 0, rate).is_none());
    }

    #[test]
    fn many_voices_fit_in_the_existing_height_and_keep_distinct_lanes() {
        let mut note = Note {
            id: 0,
            pitch: 60,
            previous_pitch: None,
            channel: 0,
            lane: 0,
            lanes: 24,
            start: 0,
            end: Some(48_000),
        };
        let first = note_transform(&note, 0, 0, 48_000).unwrap();
        note.lane = 23;
        let last = note_transform(&note, 0, 0, 48_000).unwrap();
        assert!(last.translation.y > first.translation.y);
        assert!(last.translation.y < 0.4 + 8.0 * CHANNEL_HEIGHT);
        assert!((first.scale.y - NOTE_HEIGHT / 3.0).abs() < 0.0001);
    }

    #[test]
    fn incoming_notes_grow_smoothly_at_the_far_edge() {
        let rate = 48_000;
        let mut note = Note {
            id: 0,
            pitch: 60,
            previous_pitch: None,
            channel: 0,
            lane: 0,
            lanes: 8,
            start: 8 * rate,
            end: Some(9 * rate),
        };
        assert!(note_transform(&note, 0, 0, rate).is_none());
        note.start -= rate / 4;
        let first = note_transform(&note, 0, 0, rate).unwrap();
        note.start -= rate / 4;
        let halfway = note_transform(&note, 0, 0, rate).unwrap();
        note.start -= rate / 2;
        let full = note_transform(&note, 0, 0, rate).unwrap();
        assert!((first.scale.x / full.scale.x - 0.15625).abs() < 0.0001);
        assert!((halfway.scale.x / full.scale.x - 0.5).abs() < 0.0001);
        assert!((halfway.scale.y / full.scale.y - 0.5).abs() < 0.0001);
        assert!((full.scale.x - WHITE_KEY_WIDTH * 0.46).abs() < 0.0001);
        assert!((full.scale.y - NOTE_HEIGHT).abs() < 0.0001);
        assert!((full.scale.z - TRAIL_SPEED).abs() < 0.0001);
        let origin = u32::MAX - rate / 2;
        assert_eq!(
            note_transform(&note, origin.wrapping_add(rate / 2), origin, rate),
            note_transform(&note, rate / 2, 0, rate)
        );
    }

    #[test]
    fn piano_has_88_correctly_spaced_keys() {
        let pitches: Vec<_> = (FIRST_PITCH..=LAST_PITCH).collect();
        let whites: Vec<_> = pitches
            .iter()
            .copied()
            .filter(|p| !is_black_key(*p))
            .collect();
        let blacks: Vec<_> = pitches
            .iter()
            .copied()
            .filter(|p| is_black_key(*p))
            .collect();
        assert_eq!((pitches.len(), whites.len(), blacks.len()), (88, 52, 36));
        assert_eq!((pitches[0], pitches[87]), (21, 108));
        for pair in whites.windows(2) {
            assert!((pitch_x(pair[1]) - pitch_x(pair[0]) - WHITE_KEY_WIDTH).abs() < 0.0001);
        }
        for pitch in blacks {
            let midpoint = (pitch_x(pitch - 1) + pitch_x(pitch + 1)) * 0.5;
            assert!((pitch_x(pitch) - midpoint).abs() < 0.0001);
        }
    }

    #[test]
    fn key_highlights_follow_playback_and_choose_a_stable_channel() {
        let notes = [
            Note {
                id: 0,
                pitch: 60,
                previous_pitch: None,
                channel: 3,
                lane: 3,
                lanes: 8,
                start: 5,
                end: Some(10),
            },
            Note {
                id: 1,
                pitch: 60,
                previous_pitch: None,
                channel: 1,
                lane: 1,
                lanes: 8,
                start: 7,
                end: Some(12),
            },
        ];
        let origin = u32::MAX - 2;
        assert_eq!(key_channels(&notes, origin - 1, origin, None)[60], None);
        assert_eq!(
            key_channels(&notes, origin.wrapping_add(5), origin, None)[60],
            Some(3)
        );
        assert_eq!(
            key_channels(&notes, origin.wrapping_add(7), origin, None)[60],
            Some(1)
        );
        assert_eq!(
            key_channels(&notes, origin.wrapping_add(12), origin, None)[60],
            None
        );
    }
}
