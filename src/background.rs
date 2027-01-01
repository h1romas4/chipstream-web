//! Schedule successive songs without relying on Bevy's visual update loop.
//!
//! The worker requests one file at a time, snapshots gain settings, and reports
//! scheduled tracks for UI catch-up. Cancellation serializes with scheduling.

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "background_tests.rs"]
mod tests;

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex, TryLockError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
};

use chipstream::sequencer::channel_mute::StandardChannelMute;
use chipstream::sequencer::{S98SequencerOptions, XgmSequencerOptions};
use chipstream_bevy::{
    Chip, ChipSong, ControlError, PlaybackCounter, PlaybackEvent, PlaybackEventReceiver,
    SequencerAccess, SequencerOperationResult, SongChannel, SongController,
};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};

use crate::gain::{self, GainValues};
use crate::mute;
use chipstream_web::{
    PLAYBACK_OPTIONS,
    piano_roll::Preview,
    song::{SongFormat, mdx_options, measure_duration_with_format, song_header_with_format},
};

/// Sample rate shared with the web player's song output.
const RATE: u32 = 48_000;
/// Silent gap between scheduled tracks, in output frames.
const GAP: u32 = RATE;

/// Yield between scheduler polls without blocking the browser's main thread.
struct WorkerWait {
    #[cfg(target_arch = "wasm32")]
    array: js_sys::Int32Array,
}

impl WorkerWait {
    fn new() -> Self {
        Self {
            #[cfg(target_arch = "wasm32")]
            array: js_sys::Int32Array::new(&js_sys::SharedArrayBuffer::new(4)),
        }
    }

    fn wait(&self) -> Result<(), String> {
        #[cfg(target_arch = "wasm32")]
        js_sys::Atomics::wait_with_timeout(&self.array, 0, 0, 5.0)
            .map(|_| ())
            .map_err(|error| format!("Playlist worker wait failed: {error:?}"))?;
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::sleep(std::time::Duration::from_millis(5));
        Ok(())
    }
}

/// Song bytes and optional companion data retained for playback and analysis.
pub(crate) struct LoadedSong {
    /// Decompressed song data.
    pub(crate) data: Arc<[u8]>,
    /// Optional MDX sample bank.
    pub(crate) pdx: Option<Arc<[u8]>>,
    /// Optional YM2608 rhythm ROM supplied with the drop.
    pub(crate) ym2608_rom: Option<Arc<[u8]>>,
    /// Optional YMF278B ROM supplied with the drop.
    pub(crate) ymf278b_rom: Option<Arc<[u8]>>,
    /// Format selected from the file name or signature.
    pub(crate) format: SongFormat,
}

impl LoadedSong {
    /// Obtain the VGM-compatible chip layout used by the UI and preview.
    pub(crate) fn header(&self) -> Result<soundlog::vgm::VgmHeader, String> {
        song_header_with_format(&self.data, self.pdx.as_deref(), self.format)
    }

    /// Create a playable song with the same loop and fade policy as analysis.
    pub(crate) fn chip_song(&self) -> ChipSong {
        match self.format {
            SongFormat::Vgm => ChipSong::vgm_with_options(Arc::clone(&self.data), PLAYBACK_OPTIONS),
            SongFormat::Mdx => {
                ChipSong::mdx_with_options(Arc::clone(&self.data), self.pdx.clone(), mdx_options())
            }
            SongFormat::Xgm => ChipSong::xgm_with_options(
                Arc::clone(&self.data),
                XgmSequencerOptions {
                    playback: PLAYBACK_OPTIONS.playback,
                    ..Default::default()
                },
            ),
            SongFormat::S98 => ChipSong::s98_with_options(
                Arc::clone(&self.data),
                S98SequencerOptions {
                    playback: PLAYBACK_OPTIONS.playback,
                    ..Default::default()
                },
            ),
        }
    }
}

/// Apply an optional rhythm ROM to every YM2608 instance in a sequencer.
pub(crate) fn configure_ym2608_rom(
    sequencer: &mut SequencerAccess<'_>,
    rom: Option<&[u8]>,
) -> SequencerOperationResult {
    if let Some(rom) = rom {
        for (chip, instance) in sequencer.chip_instances() {
            if chip == Chip::Ym2608 {
                sequencer.set_ym2608_rhythm_rom(instance, rom)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn configure_ymf278b_rom(
    sequencer: &mut SequencerAccess<'_>,
    rom: Option<&[u8]>,
) -> SequencerOperationResult {
    if let Some(rom) = rom {
        for (chip, instance) in sequencer.chip_instances() {
            if chip == Chip::Ymf278b {
                sequencer.set_ymf278b_rom(instance, rom)?;
            }
        }
    }
    Ok(())
}

/// Worker notifications shared with the UI for a scheduled track.
#[derive(Default)]
pub(crate) struct TrackStatus {
    /// The audio worker accepted and prepared the scheduled channel.
    pub(crate) prepared: AtomicBool,
    /// The audio worker reported that the channel finished.
    pub(crate) finished: AtomicBool,
}

/// A future song accepted by the audio worker and awaiting UI catch-up.
pub(crate) struct ScheduledTrack {
    /// Original file name used for display and errors.
    pub(crate) name: String,
    /// Song and companion bytes retained for analysis.
    pub(crate) song: Arc<LoadedSong>,
    /// Song duration in output frames, excluding the gap.
    pub(crate) duration: u32,
    /// Scheduled song channel.
    pub(crate) channel: SongChannel,
    /// Expected start on the wrapping decoder output-frame timeline.
    pub(crate) origin: u32,
    /// Mute policy attached to the scheduled sequencer.
    pub(crate) policy: Arc<StandardChannelMute>,
    /// Gain revision applied when this song was scheduled.
    pub(crate) gain_revision: u64,
    /// Preparation and completion flags updated by the scheduler.
    pub(crate) status: Arc<TrackStatus>,
    /// Index in the original playlist.
    pub(crate) index: usize,
}

/// Scheduler updates consumed by the Bevy app.
pub(crate) enum Message {
    /// Measured duration for a song channel.
    Duration(SongChannel, u32),
    /// A future song was accepted for scheduling.
    Scheduled(ScheduledTrack),
    /// Scheduling or playback failed.
    Error(String),
    /// The last song finished and no more files remain.
    Complete,
}

/// Loader response containing the file name and its result.
pub(crate) type LoadedFile = (String, Result<Arc<LoadedSong>, String>);

/// Serialize cancellation with acceptance of new scheduled channels.
#[derive(Default)]
struct Gate {
    /// Prevent further scheduling after cancellation acquires the gate.
    cancelled: bool,
    /// Accepted channels that may still need to be stopped.
    active: Vec<(SongChannel, Arc<TrackStatus>)>,
}

/// Handle for a playlist scheduler independent of Bevy's update loop.
pub(crate) struct Background {
    controller: SongController,
    gate: Arc<Mutex<Gate>>,
    cancelled: Arc<AtomicBool>,
    gains: Arc<Mutex<(GainValues, u64)>>,
    _files: Sender<LoadedFile>,
    messages: Arc<Mutex<VecDeque<Message>>>,
    thread: wasm_thread::JoinHandle<()>,
    reported_exit: AtomicBool,
}

impl Background {
    /// Start scheduling and return the file-request and file-result channels.
    ///
    /// `current` is already playing; `count` is the number of files still to
    /// load. Future tracks use the latest available gain snapshot.
    pub(crate) fn start(
        controller: SongController,
        events: PlaybackEventReceiver,
        current: SongChannel,
        song: Arc<LoadedSong>,
        index: usize,
        count: usize,
        counter: PlaybackCounter,
        gains: GainValues,
        revision: u64,
    ) -> Result<(Self, UnboundedReceiver<()>, Sender<LoadedFile>), String> {
        let (requests, request_receiver) = unbounded();
        let (files, file_receiver) = mpsc::channel();
        let messages = Arc::new(Mutex::new(VecDeque::new()));
        let gate = Arc::new(Mutex::new(Gate::default()));
        let cancelled = Arc::new(AtomicBool::new(false));
        let gains = Arc::new(Mutex::new((gains, revision)));
        let worker = Worker {
            controller: controller.clone(),
            events,
            current,
            current_song: song,
            remaining: count,
            index,
            counter,
            requests,
            files: file_receiver,
            messages: Arc::clone(&messages),
            gate: Arc::clone(&gate),
            cancelled: Arc::clone(&cancelled),
            gains: Arc::clone(&gains),
        };
        let thread = wasm_thread::Builder::new()
            .name("playlist-scheduler".into())
            .spawn(move || worker.run())
            .map_err(|error| format!("Could not start playlist scheduler: {error}"))?;
        Ok((
            Self {
                controller,
                gate,
                cancelled,
                gains,
                _files: files.clone(),
                messages,
                thread,
                reported_exit: AtomicBool::new(false),
            },
            request_receiver,
            files,
        ))
    }

    /// Drain available updates without waiting for the worker's message lock.
    ///
    /// An unexpected worker exit is reported as an error message once.
    pub(crate) fn take_messages(&self) -> Result<Vec<Message>, String> {
        match self.messages.try_lock() {
            Ok(mut messages) => {
                let mut output: Vec<_> = messages.drain(..).collect();
                let finished = output
                    .iter()
                    .any(|message| matches!(message, Message::Error(_) | Message::Complete));
                if finished {
                    self.reported_exit.store(true, Ordering::Release);
                } else if self.thread.is_finished()
                    && !self.cancelled.load(Ordering::Acquire)
                    && !self.reported_exit.swap(true, Ordering::AcqRel)
                {
                    output.push(Message::Error(
                        "Playlist scheduler stopped unexpectedly".into(),
                    ));
                }
                Ok(output)
            }
            Err(TryLockError::WouldBlock) => Ok(Vec::new()),
            Err(TryLockError::Poisoned(_)) => Err("Playlist message state poisoned".into()),
        }
    }

    /// Cancel scheduling before stopping any accepted future channels.
    ///
    /// Returns false if the control queue or the gate is temporarily busy.
    pub(crate) fn cancel(&self, current: Option<SongChannel>) -> Result<bool, String> {
        self.cancelled.store(true, Ordering::Release);
        let mut gate = match self.gate.try_lock() {
            Ok(gate) => gate,
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(TryLockError::Poisoned(_)) => {
                return Err("Playlist scheduler state poisoned".into());
            }
        };
        gate.cancelled = true;
        while let Some((channel, status)) = gate.active.last() {
            if Some(*channel) == current || status.finished.load(Ordering::Acquire) {
                gate.active.pop();
                continue;
            }
            match self.controller.stop(*channel) {
                Ok(()) => {
                    gate.active.pop();
                }
                Err(ControlError::QueueFull | ControlError::ControlStateBusy) => return Ok(false),
                Err(error) => return Err(format!("Could not cancel scheduled song: {error}")),
            }
        }
        Ok(true)
    }

    /// Publish gain settings for future tracks when the shared lock is free.
    pub(crate) fn set_gains(&self, values: &GainValues, revision: u64) -> Result<(), String> {
        match self.gains.try_lock() {
            Ok(mut gains) => {
                if gains.1 != revision {
                    *gains = (values.clone(), revision);
                }
                Ok(())
            }
            Err(TryLockError::WouldBlock) => Ok(()),
            Err(TryLockError::Poisoned(_)) => Err("Playlist gain state poisoned".into()),
        }
    }
}

/// Measures songs and schedules their successors on the audio timeline.
struct Worker {
    /// Controller and event receiver for scheduling and tracking songs.
    controller: SongController,
    events: PlaybackEventReceiver,
    /// Current song channel and data used to measure its duration.
    current: SongChannel,
    current_song: Arc<LoadedSong>,
    /// Number of files not yet requested and the current playlist index.
    remaining: usize,
    index: usize,
    /// Decoder counter used to discard obsolete scheduled-track messages.
    counter: PlaybackCounter,
    /// Browser-side file requests and responses.
    requests: UnboundedSender<()>,
    files: Receiver<LoadedFile>,
    /// Updates consumed by the Bevy app.
    messages: Arc<Mutex<VecDeque<Message>>>,
    /// Shared scheduling/cancellation gate and cancellation signal.
    gate: Arc<Mutex<Gate>>,
    cancelled: Arc<AtomicBool>,
    /// Latest gain values and their revision.
    gains: Arc<Mutex<(GainValues, u64)>>,
}

impl Worker {
    /// Run the scheduler and forward non-cancellation errors to the UI.
    fn run(mut self) {
        if let Err(error) = self.run_inner()
            && !self.cancelled.load(Ordering::Acquire)
        {
            match self.messages.lock() {
                Ok(mut messages) => messages.push_back(Message::Error(error)),
                Err(_) => eprintln!("Playlist message state poisoned: {error}"),
            }
        }
    }

    /// Ask the browser-side loader for one remaining playlist entry.
    fn request_file(&mut self) -> Result<(), String> {
        if self.remaining > 0 {
            self.requests
                .unbounded_send(())
                .map_err(|_| "Playlist file loader stopped".to_owned())?;
            self.remaining -= 1;
        }
        Ok(())
    }

    /// Measure a song, falling back to incremental preview when necessary.
    fn duration(&self, song: &LoadedSong) -> Result<u32, String> {
        let measured =
            measure_duration_with_format(&song.data, song.pdx.as_deref(), song.format, RATE)?;
        if let Some(frames) = measured.finite_frames() {
            return Ok(frames);
        }
        let mut preview =
            Preview::new_with_format(&song.data, song.pdx.as_deref(), song.format, RATE)?;
        let mut position = 0u32;
        loop {
            if self.cancelled.load(Ordering::Acquire) {
                return Err("Playlist cancelled".into());
            }
            let snapshot = preview.scan(position, RATE * 9)?;
            if let Some(end) = snapshot.end_frame {
                return Ok(end);
            }
            position = position
                .checked_add(RATE * 9)
                .ok_or("Song duration exceeds the playlist timeline")?;
        }
    }

    /// Process playback events, file results, and scheduling until completion.
    fn run_inner(&mut self) -> Result<(), String> {
        let wait = WorkerWait::new();
        let mut loading = self.remaining > 0;
        self.request_file()?;
        let mut duration = self.duration(&self.current_song)?;
        self.messages
            .lock()
            .map_err(|_| "Playlist message state poisoned")?
            .push_back(Message::Duration(self.current, duration));
        let mut origin = None;
        let mut loaded: Option<(String, Arc<LoadedSong>, u32)> = None;
        let mut scheduled: Option<(SongChannel, u32, u32)> = None;

        loop {
            if self.cancelled.load(Ordering::Acquire) {
                return Ok(());
            }
            {
                let mut messages = self
                    .messages
                    .lock()
                    .map_err(|_| "Playlist message state poisoned")?;
                crate::playlist::retain_latest_started(
                    &mut messages,
                    self.counter.output_frames(),
                    |message| match message {
                        Message::Scheduled(track) => Some(track.origin),
                        _ => None,
                    },
                );
            }
            while let Some(event) = self.events.try_recv().map_err(|error| error.to_string())? {
                match event {
                    PlaybackEvent::Started { channel, frame } if channel == self.current => {
                        origin = Some(frame);
                    }
                    PlaybackEvent::Started { channel, frame }
                        if scheduled.as_ref().is_some_and(|next| next.0 == channel) =>
                    {
                        let (_, expected, next_duration) = scheduled.take().expect("checked");
                        if frame != expected {
                            return Err("Scheduled song started at an unexpected frame".into());
                        }
                        self.current = channel;
                        origin = Some(frame);
                        duration = next_duration;
                        loading = self.remaining > 0;
                        self.request_file()?;
                    }
                    PlaybackEvent::Scheduled(channel) => {
                        let gate = self
                            .gate
                            .lock()
                            .map_err(|_| "Playlist scheduler state poisoned")?;
                        if let Some((_, status)) = gate.active.iter().find(|item| item.0 == channel)
                        {
                            status.prepared.store(true, Ordering::Release);
                        }
                    }
                    PlaybackEvent::Finished(channel) => {
                        let mut gate = self
                            .gate
                            .lock()
                            .map_err(|_| "Playlist scheduler state poisoned")?;
                        if let Some(index) = gate.active.iter().position(|item| item.0 == channel) {
                            let (_, status) = gate.active.remove(index);
                            status.finished.store(true, Ordering::Release);
                        }
                        if channel == self.current
                            && !loading
                            && loaded.is_none()
                            && scheduled.is_none()
                            && self.remaining == 0
                        {
                            self.messages
                                .lock()
                                .map_err(|_| "Playlist message state poisoned")?
                                .push_back(Message::Complete);
                            return Ok(());
                        }
                    }
                    PlaybackEvent::Error {
                        channel, message, ..
                    } if channel.is_none()
                        || channel == Some(self.current)
                        || scheduled
                            .as_ref()
                            .is_some_and(|next| Some(next.0) == channel) =>
                    {
                        return Err(format!("Playlist playback error: {message}"));
                    }
                    _ => {}
                }
            }

            if let (Some(origin), Some((name, song, next_duration))) = (origin, loaded.as_ref())
                && scheduled.is_none()
            {
                let (values, revision) = self
                    .gains
                    .lock()
                    .map_err(|_| "Playlist gain state poisoned")?
                    .clone();
                let policy = Arc::new(StandardChannelMute::default());
                let factory_policy = Arc::clone(&policy);
                let configure_policy = Arc::clone(&policy);
                let rom = song.ym2608_rom.clone();
                let ymf278b_rom = song.ymf278b_rom.clone();
                let frame = origin.wrapping_add(duration).wrapping_add(GAP);
                let mut gate = self
                    .gate
                    .lock()
                    .map_err(|_| "Playlist scheduler state poisoned")?;
                if gate.cancelled || self.cancelled.load(Ordering::Acquire) {
                    return Ok(());
                }
                match self.controller.schedule_configured_with_factories(
                    &song.chip_song(),
                    values.song_gain(),
                    frame,
                    move |factories| mute::register_factories(factories, factory_policy),
                    move |sequencer| {
                        configure_ym2608_rom(sequencer, rom.as_deref())?;
                        configure_ymf278b_rom(sequencer, ymf278b_rom.as_deref())?;
                        sequencer.set_channel_mute(Some(configure_policy));
                        gain::apply(sequencer, &values)?;
                        Ok(())
                    },
                ) {
                    Ok(channel) => {
                        let status = Arc::new(TrackStatus::default());
                        gate.active.push((channel, Arc::clone(&status)));
                        let item = ScheduledTrack {
                            name: name.clone(),
                            song: Arc::clone(song),
                            duration: *next_duration,
                            channel,
                            origin: frame,
                            policy,
                            gain_revision: revision,
                            status,
                            index: self.index + 1,
                        };
                        self.index += 1;
                        self.messages
                            .lock()
                            .map_err(|_| "Playlist message state poisoned")?
                            .push_back(Message::Scheduled(item));
                        scheduled = Some((channel, frame, *next_duration));
                        loaded = None;
                    }
                    Err(ControlError::QueueFull | ControlError::ControlStateBusy) => {}
                    Err(error) => return Err(format!("{name}: Could not schedule song: {error}")),
                }
            }
            match self.files.try_recv() {
                Ok((name, result)) => {
                    loading = false;
                    if loaded.is_some() {
                        return Err("Playlist loader returned an unexpected file".into());
                    }
                    let song = result.map_err(|error| format!("{name}: {error}"))?;
                    let duration = self
                        .duration(&song)
                        .map_err(|error| format!("{name}: {error}"))?;
                    loaded = Some((name, song, duration));
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
            wait.wait()?;
        }
    }
}
