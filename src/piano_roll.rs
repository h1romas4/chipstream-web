//! Incremental song analysis and note intervals for the visual piano roll.
//!
//! Note positions are output-rate frames relative to the song origin, while
//! callers supply wrapping decoder frames when querying the visible window.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    rc::Rc,
};

use soundlog::{
    ChipId, Instance, VgmCommand,
    chip::{self, Chip, event::StateEvent},
    mdx::convert::{MdxLoopMarker, to_vgm_stream_generator_with_loop_marker},
    s98::{S98Document, S98LoopMarker, S98PlaybackOptions, S98VgmGenerator},
    vgm::{VgmCallbackStream, VgmHeader, header::Ay8910ChipType, stream::StreamResult},
    xgm::{XgmDocument, XgmLoopMarker, XgmPlaybackOptions, XgmVgmGenerator},
};

use crate::{
    FADEOUT_SECONDS, LOOP_BASE, LOOP_MODIFIER, PLAYBACK_OPTIONS,
    song::{SongFormat, mdx_options, mdx_package, song_header_with_format},
};

const MAX_NOTES: usize = 8192;
const MAX_PENDING: usize = 8192;
const VGM_SAMPLE_RATE: u64 = 44_100;

/// Incrementally scan a song without rendering its audio.
///
/// The callback stream converts chip writes into note intervals. Scanning
/// follows the player's loop and fade settings and keeps only notes needed
/// from the requested position onward.
pub struct Preview {
    /// Converted command stream and chip state trackers.
    stream: VgmCallbackStream<'static>,
    /// Note intervals populated by the stream callbacks.
    roll: Rc<RefCell<PianoRoll>>,
    /// Scanned position in 44.1 kHz VGM samples.
    elapsed: Rc<Cell<u64>>,
    /// Error raised by a callback and reported after consuming the command.
    callback_error: Rc<RefCell<Option<&'static str>>>,
    /// Remaining VGM samples in the current wait command.
    wait: u64,
    /// Rate used to convert source samples to output frames.
    output_rate: u32,
    /// Whether the stream or configured fade has ended.
    done: bool,
    /// Whether the song declares at least one supported pitched chip.
    has_pitched_chip: bool,
    /// Loop boundary reported by formats converted to VGM commands.
    loop_marker: Option<LoopMarker>,
    /// End of the fade in VGM samples once a loop boundary is known.
    fade_end: Option<u64>,
}

/// Format-specific loop marker exposed by a generated command stream.
enum LoopMarker {
    Mdx(MdxLoopMarker),
    Xgm(XgmLoopMarker),
    S98(S98LoopMarker),
}

impl LoopMarker {
    fn boundary(&self, elapsed: u64) -> Option<u64> {
        match self {
            Self::Mdx(marker) => marker.reached().then_some(elapsed),
            Self::Xgm(marker) => marker.reached().then_some(elapsed),
            Self::S98(marker) => marker.sample().map(u64::from),
        }
    }
}

/// Notes and completion information from one preview scan.
pub struct PreviewSnapshot {
    /// Notes retained from the current analysis position onward.
    pub notes: Vec<Note>,
    /// Whether analysis has reached the end of the song.
    pub done: bool,
    /// Whether the song declares a supported pitched chip.
    pub has_pitched_chip: bool,
    /// Song duration in output frames, when analysis has reached the end.
    pub end_frame: Option<u32>,
}

fn pitched_chip(chip: &Chip, clock: f32) -> Option<(ChipId, u16)> {
    use chip::state::*;
    macro_rules! info {
        ($id:ident, $state:ident) => {
            Some((ChipId::$id, $state::new(clock).channel_count() as u16))
        };
    }
    match chip {
        Chip::Ym2151 => info!(Ym2151, Ym2151State),
        Chip::Ym2203 => info!(Ym2203, Ym2203State),
        Chip::Ym2413 => info!(Ym2413, Ym2413State),
        Chip::Ym2608 => info!(Ym2608, Ym2608State),
        Chip::Ym2610b => info!(Ym2610, Ym2610bState),
        Chip::Ym2612 => info!(Ym2612, Ym2612State),
        Chip::Ym3526 => info!(Ym3526, Ym3526State),
        Chip::Y8950 => info!(Y8950, Y8950State),
        Chip::Ym3812 => info!(Ym3812, Ym3812State),
        Chip::Ymf262 => info!(Ymf262, Ymf262State),
        Chip::Ymf278b => info!(Ymf278b, Ymf278bState),
        Chip::Ymf271 => info!(Ymf271, Ymf271State),
        Chip::Sn76489 => info!(Sn76489, Sn76489State),
        Chip::Ay8910 => info!(Ay8910, Ay8910State),
        Chip::WonderSwan => info!(WonderSwan, WonderSwanState),
        Chip::Vsu => info!(Vsu, VsuState),
        Chip::Saa1099 => info!(Saa1099, Saa1099State),
        Chip::K051649 => info!(K051649, K051649State),
        Chip::Huc6280 => info!(Huc6280, Huc6280State),
        Chip::Pokey => info!(Pokey, PokeyState),
        Chip::GbDmg => info!(GbDmg, GbDmgState),
        Chip::NesApu => info!(NesApu, NesApuState),
        Chip::Mikey => info!(Mikey, MikeyState),
        _ => None,
    }
}

/// The piano-roll lane range occupied by a chip instance.
pub struct VoiceSource {
    /// Chip model described by the header.
    pub chip: Chip,
    /// Instance number within the chip model.
    pub instance: Instance,
    /// Chip identifier used by state events.
    pub id: ChipId,
    /// First global lane assigned to this instance.
    pub lane_base: u16,
    /// Number of lanes reserved for this instance.
    pub channels: u16,
}

/// Returns pitched chip instances in the order used by piano-roll lanes.
///
/// Each instance reserves a contiguous lane range, including channels that
/// may not produce pitched notes. Returns an error if the lane count overflows.
pub fn voice_layout(header: &VgmHeader) -> Result<Vec<VoiceSource>, String> {
    let mut sources = Vec::new();
    let mut lanes = 0_u16;
    for (instance, chip, clock) in header.chip_instances().0 {
        if let Some((id, channels)) = pitched_chip(&chip, clock) {
            sources.push(VoiceSource {
                chip,
                instance,
                id,
                lane_base: lanes,
                channels,
            });
            lanes = lanes
                .checked_add(channels)
                .ok_or("Too many piano roll voices")?;
        }
    }
    Ok(sources)
}

impl Preview {
    /// Create a preview for a signature-detected song.
    pub fn new(data: &[u8], output_rate: u32) -> Result<Self, String> {
        Self::new_with_format(data, None, SongFormat::detect(data)?, output_rate)
    }

    /// Create a preview for a specified format and optional MDX sample bank.
    pub fn new_with_format(
        data: &[u8],
        pdx: Option<&[u8]>,
        format: SongFormat,
        output_rate: u32,
    ) -> Result<Self, String> {
        if output_rate == 0 {
            return Err("Piano roll output rate must be nonzero".into());
        }
        let (header, extra, mut stream, loop_marker) = match format {
            SongFormat::Vgm => {
                let header = VgmHeader::from_bytes(data)
                    .map_err(|error| format!("Could not analyze song header: {error}"))?;
                let extra = header
                    .extra_header_from_bytes(data)
                    .map_err(|error| format!("Could not analyze song extra header: {error}"))?;
                let mut stream = VgmCallbackStream::from_vgm(data)
                    .map_err(|error| format!("Could not analyze song: {error}"))?;
                stream.set_loop_count(PLAYBACK_OPTIONS.playback.loop_count);
                stream.set_loop_base(LOOP_BASE);
                stream.set_loop_modifier(LOOP_MODIFIER);
                stream.set_fadeout_samples(Some((FADEOUT_SECONDS * VGM_SAMPLE_RATE) as usize));
                (header, extra, stream, None)
            }
            SongFormat::Mdx => {
                let header = song_header_with_format(data, pdx, format)?;
                let package = mdx_package(data, pdx)?;
                let (generator, marker) =
                    to_vgm_stream_generator_with_loop_marker(package, mdx_options().into())
                        .map_err(|error| format!("Could not analyze MDX: {error}"))?;
                (
                    header,
                    None,
                    VgmCallbackStream::from_generator(generator),
                    Some(LoopMarker::Mdx(marker)),
                )
            }
            SongFormat::Xgm => {
                let document = XgmDocument::parse(data)
                    .map_err(|error| format!("Could not analyze XGM: {error}"))?;
                let header = document.header.timing.vgm_header();
                let options = XgmPlaybackOptions {
                    loop_count: PLAYBACK_OPTIONS.playback.loop_count,
                    ..Default::default()
                };
                let (generator, marker) = XgmVgmGenerator::new_with_loop_marker(document, options)
                    .map_err(|error| format!("Could not analyze XGM: {error}"))?;
                (
                    header,
                    None,
                    VgmCallbackStream::from_generator(Box::new(generator)),
                    Some(LoopMarker::Xgm(marker)),
                )
            }
            SongFormat::S98 => {
                let document = S98Document::parse(data)
                    .map_err(|error| format!("Could not analyze S98: {error}"))?;
                let options = S98PlaybackOptions {
                    loop_count: PLAYBACK_OPTIONS.playback.loop_count,
                    ..Default::default()
                };
                let (generator, marker) = S98VgmGenerator::new_with_loop_marker(document, options)
                    .map_err(|error| format!("Could not analyze S98: {error}"))?;
                let header = generator.vgm_header().clone();
                (
                    header,
                    None,
                    VgmCallbackStream::from_generator(Box::new(generator)),
                    Some(LoopMarker::S98(marker)),
                )
            }
        };

        let layout = voice_layout(&header)?;
        let mut instances = header.chip_instances();
        instances.0.retain(|(instance, chip, _)| {
            layout
                .iter()
                .any(|source| source.chip == *chip && source.instance == *instance)
        });
        let mut offsets = HashMap::new();
        let lanes = layout
            .last()
            .map_or(0, |source| source.lane_base + source.channels);
        for ((instance, _, clock), source) in instances.0.iter_mut().zip(&layout) {
            if let Some(raw) = extra
                .as_ref()
                .and_then(|extra| extra.chip_clock(source.id, *instance))
            {
                *clock = (raw & 0x3fff_ffff) as f32;
            }
            offsets.insert((source.id, *instance as u8), source.lane_base);
        }
        stream.track_chips(&instances);
        for (instance, chip, clock) in &instances.0 {
            if *chip == Chip::Sn76489 {
                stream.track_state_with(
                    *instance,
                    chip::state::Sn76489State::with_config(
                        *clock,
                        header.sn76489_flags.clock_divider_8,
                        header.sn76489_flags.frequency_0_is_400,
                    ),
                );
            } else if *chip == Chip::Ay8910 {
                let clock = if header.ay8910_flags.ym_pin26_low
                    && matches!(
                        header.ay_chip_type,
                        Ay8910ChipType::Ym2149
                            | Ay8910ChipType::Ym3439
                            | Ay8910ChipType::Ymz284
                            | Ay8910ChipType::Ymz294
                    ) {
                    *clock / 2.0
                } else {
                    *clock
                };
                stream.track_state_with(*instance, chip::state::Ay8910State::new(clock));
            } else if format == SongFormat::Vgm && *chip == Chip::NesApu {
                use chip::state::ChipState;
                let mut state = chip::state::NesApuState::new(*clock);
                // Match the VGM sequencer's initial channel-enable compatibility.
                let _ = state.on_register_write(0x15, 0x0f);
                stream.track_state_with(*instance, state);
            }
        }
        let has_pitched_chip = !instances.0.is_empty();
        let roll = Rc::new(RefCell::new(PianoRoll::default()));
        let elapsed = Rc::new(Cell::new(0_u64));
        let callback_error = Rc::new(RefCell::new(None));
        let offsets = Rc::new(offsets);
        macro_rules! register {
            ($id:ident, $spec:ident) => {{
                let roll = Rc::clone(&roll);
                let elapsed = Rc::clone(&elapsed);
                let callback_error = Rc::clone(&callback_error);
                let offsets = Rc::clone(&offsets);
                stream.on_write::<chip::$spec, _>(move |instance: Instance, _, _, changes| {
                    if let Some(changes) = changes {
                        let Some(frame) = sample_to_frame(elapsed.get(), output_rate) else {
                            *callback_error.borrow_mut() =
                                Some("Song is too long for piano roll analysis");
                            return;
                        };
                        let Some(&lane_base) = offsets.get(&(ChipId::$id, instance as u8)) else {
                            *callback_error.borrow_mut() =
                                Some("Piano roll received an untracked chip instance");
                            return;
                        };
                        for event in changes {
                            roll.borrow_mut().record(TimedEvent {
                                frame,
                                chip: ChipId::$id,
                                instance: instance as u8,
                                lane_base,
                                lanes,
                                event,
                            });
                        }
                    }
                });
            }};
        }
        register!(Ym2151, Ym2151Spec);
        register!(Ym2203, Ym2203Spec);
        register!(Ym2413, Ym2413Spec);
        register!(Ym2608, Ym2608Spec);
        register!(Ym2610, Ym2610Spec);
        register!(Ym2612, Ym2612Spec);
        register!(Ym3526, Ym3526Spec);
        register!(Y8950, Y8950Spec);
        register!(Ym3812, Ym3812Spec);
        register!(Ymf262, Ymf262Spec);
        register!(Ymf278b, Ymf278bSpec);
        register!(Ymf271, Ymf271Spec);
        register!(Sn76489, PsgSpec);
        register!(Ay8910, Ay8910Spec);
        register!(WonderSwan, WonderSwanRegSpec);
        register!(Vsu, VsuSpec);
        register!(Saa1099, Saa1099Spec);
        register!(K051649, Scc1Spec);
        register!(Huc6280, Huc6280Spec);
        register!(Pokey, PokeySpec);
        register!(GbDmg, GbDmgSpec);
        register!(NesApu, NesApuSpec);
        register!(Mikey, MikeySpec);

        Ok(Self {
            stream,
            roll,
            elapsed,
            callback_error,
            wait: 0,
            output_rate,
            done: false,
            has_pitched_chip,
            loop_marker,
            fade_end: None,
        })
    }

    /// Scan forward through the requested window and discard older notes.
    ///
    /// `position` and `window` are output-rate frames relative to the song
    /// origin. Analysis only advances; callers should supply increasing
    /// positions. Limits and malformed streams are returned as errors.
    pub fn scan(&mut self, position: u32, window: u32) -> Result<PreviewSnapshot, String> {
        let target = position
            .checked_add(window)
            .filter(|target| *target <= i32::MAX as u32)
            .ok_or("Song is too long for piano roll analysis")?;
        self.roll.borrow_mut().prune(position);
        let mut steps = 0;
        while !self.done {
            if self.fade_end.is_some_and(|end| self.elapsed.get() >= end) {
                self.done = true;
                break;
            }
            let scanned = sample_to_frame(self.elapsed.get(), self.output_rate)
                .ok_or("Song is too long for piano roll analysis")?;
            if scanned >= target {
                break;
            }
            if self.wait > 0 {
                let mut step = self.wait.min(1024);
                if let Some(end) = self.fade_end {
                    step = step.min(end.saturating_sub(self.elapsed.get()));
                }
                self.elapsed.set(
                    self.elapsed
                        .get()
                        .checked_add(step)
                        .ok_or("Song is too long for piano roll analysis")?,
                );
                self.wait -= step;
            } else {
                match self
                    .stream
                    .next()
                    .transpose()
                    .map_err(|error| format!("Could not analyze song: {error}"))?
                {
                    Some(StreamResult::Command(VgmCommand::WaitSamples(samples))) => {
                        self.wait = u64::from(samples.0);
                    }
                    Some(StreamResult::Command(_)) => {}
                    Some(StreamResult::NeedsMoreData) => {
                        return Err("Song data ended before piano roll analysis completed".into());
                    }
                    Some(StreamResult::EndOfStream) | None => self.done = true,
                }
                if self.fade_end.is_none()
                    && let Some(boundary) = self
                        .loop_marker
                        .as_ref()
                        .and_then(|marker| marker.boundary(self.elapsed.get()))
                {
                    self.fade_end = Some(
                        boundary
                            .checked_add(FADEOUT_SECONDS * VGM_SAMPLE_RATE)
                            .ok_or("Song is too long for piano roll analysis")?,
                    );
                }
            }
            if let Some(error) = *self.callback_error.borrow() {
                return Err(error.into());
            }
            if self.roll.borrow().incomplete() {
                return Err("Piano roll analysis exceeded its limits".into());
            }
            steps += 1;
            if steps == 256 {
                self.roll.borrow_mut().prune(position);
                steps = 0;
            }
        }
        let scanned = sample_to_frame(self.elapsed.get(), self.output_rate)
            .ok_or("Song is too long for piano roll analysis")?;
        let mut roll = self.roll.borrow_mut();
        roll.prune(position);
        Ok(PreviewSnapshot {
            notes: roll.snapshot(scanned),
            done: self.done,
            has_pitched_chip: self.has_pitched_chip,
            end_frame: self.done.then_some(scanned),
        })
    }
}

fn sample_to_frame(samples: u64, output_rate: u32) -> Option<u32> {
    // Match VgmSequencer's rounded Q0.32 step and initial half-frame phase.
    let rate = u64::from(output_rate);
    let fraction =
        ((rate % VGM_SAMPLE_RATE) * (1_u64 << 32) + VGM_SAMPLE_RATE / 2) / VGM_SAMPLE_RATE;
    let whole = (rate / VGM_SAMPLE_RATE).checked_mul(samples)?;
    let fractional = fraction.checked_mul(samples)?.checked_add(1_u64 << 31)? >> 32;
    let frame = whole.checked_add(fractional)?;
    (frame <= i32::MAX as u64).then_some(frame as u32)
}

/// Chip state event positioned on a song's output-frame timeline.
pub struct TimedEvent {
    /// Event position in output-rate frames.
    pub frame: u32,
    /// Chip identifier and instance associated with the state change.
    pub chip: ChipId,
    /// Instance number within the chip model.
    pub instance: u8,
    /// First piano-roll lane for this instance.
    pub lane_base: u16,
    /// Total number of piano-roll lanes in the song.
    pub lanes: u16,
    /// Key or tone change emitted by the chip state tracker.
    pub event: StateEvent,
}

/// A pitched voice interval relative to the song's output-frame origin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    /// Identifier used to distinguish repeated notes on the same voice.
    pub id: u64,
    /// MIDI note number derived from the tracked frequency.
    pub pitch: u8,
    /// Previous pitch on this chip instance and channel, if known.
    pub previous_pitch: Option<u8>,
    /// Channel number within the chip instance.
    pub channel: u8,
    /// Global piano-roll lane for this voice.
    pub lane: u16,
    /// Total number of lanes in the song.
    pub lanes: u16,
    /// Inclusive start position in output frames.
    pub start: u32,
    /// Exclusive end position, or `None` while the voice remains active.
    pub end: Option<u32>,
}

/// Whether a note is active at the playback frame.
pub fn note_is_active(note: &Note, now: u32, origin: u32) -> bool {
    let position = now.wrapping_sub(origin) as i32;
    position >= 0
        && note.start <= position as u32
        && note.end.is_some_and(|end| (position as u32) < end)
}

/// Returns the active lane for each pitch, optionally restricted to one lane.
///
/// When several voices play the same pitch, the lowest global lane wins.
pub fn key_channels(
    notes: &[Note],
    now: u32,
    origin: u32,
    focused: Option<u16>,
) -> [Option<u16>; 256] {
    let mut active = [None; 256];
    for note in notes {
        if focused.is_none_or(|lane| lane == note.lane) && note_is_active(note, now, origin) {
            let channel = &mut active[note.pitch as usize];
            *channel = Some(channel.map_or(note.lane, |current: u16| current.min(note.lane)));
        }
    }
    active
}

/// Returns the pitch range of a lane's sounding and upcoming notes in a window.
pub fn focused_pitch_range(
    notes: &[Note],
    lane: u16,
    now: u32,
    origin: u32,
    window: u32,
    pitches: std::ops::RangeInclusive<u8>,
) -> Option<(u8, u8)> {
    let mut range: Option<(u8, u8)> = None;
    for note in notes {
        if note.lane != lane || !pitches.contains(&note.pitch) {
            continue;
        }
        if let Some((start, end)) = future_offsets(note, now, origin, window)
            && end > start
        {
            range = Some(match range {
                Some((low, high)) => (low.min(note.pitch), high.max(note.pitch)),
                None => (note.pitch, note.pitch),
            });
        }
    }
    range
}

/// Clip a note interval to the upcoming window on a wrapping output timeline.
///
/// `now` and `origin` are wrapping decoder frames; the note interval and
/// returned offsets use output frames relative to the song and playhead.
/// Open notes without an end are not included.
pub fn future_offsets(note: &Note, now: u32, origin: u32, window: u32) -> Option<(u32, u32)> {
    let position = i64::from(now.wrapping_sub(origin) as i32);
    let start = i64::from(note.start) - position;
    let end = i64::from(note.end?) - position;
    let window = i64::from(window);
    if end < 0 || start > window {
        return None;
    }
    Some((start.clamp(0, window) as u32, end.clamp(0, window) as u32))
}

/// Accumulate chip state changes into finished and active note intervals.
///
/// `record` applies analysis events immediately; `push` and `advance` instead
/// consume queued events as a wrapping playback timeline progresses. Exceeding
/// the bounded event or note storage invalidates the accumulated state.
#[derive(Default)]
pub struct PianoRoll {
    /// State changes waiting for their playback frame.
    pending: VecDeque<TimedEvent>,
    /// Open notes indexed by chip, instance, and channel.
    active: HashMap<(ChipId, u8, u8), Note>,
    /// Completed notes retained within the current window.
    finished: VecDeque<Note>,
    /// Last pitched note on each voice, retained across pruning.
    previous_pitches: HashMap<(ChipId, u8, u8), u8>,
    /// Identifier assigned to the next note interval.
    next_id: u64,
    /// Whether storage limits or an explicit invalidation discarded the state.
    incomplete: bool,
}

impl PianoRoll {
    fn prune(&mut self, position: u32) {
        self.finished
            .retain(|note| note.end.is_some_and(|end| end >= position));
    }

    fn snapshot(&self, scanned: u32) -> Vec<Note> {
        self.finished
            .iter()
            .cloned()
            .chain(self.active.values().cloned().map(|mut note| {
                note.end = Some(scanned);
                note
            }))
            .collect()
    }

    /// Apply a state event immediately unless the analysis is incomplete.
    pub fn record(&mut self, event: TimedEvent) {
        if !self.incomplete {
            self.apply(event);
        }
    }

    /// Close active notes at the song end and return all retained intervals.
    ///
    /// Returns `None` if the analysis was invalidated.
    pub fn finish_analysis(mut self, end_frame: u32) -> Option<Vec<Note>> {
        if self.incomplete {
            return None;
        }
        for (_, mut note) in self.active.drain() {
            note.end = Some(end_frame);
            self.finished.push_back(note);
        }
        Some(self.finished.into_iter().collect())
    }

    /// Queue a playback event; exceeding the pending limit invalidates state.
    pub fn push(&mut self, event: TimedEvent) {
        if self.incomplete {
            return;
        }
        if self.pending.len() == MAX_PENDING {
            self.mark_incomplete();
            return;
        }
        self.pending.push_back(event);
    }

    /// Apply due events and retain finished notes within the trailing window.
    pub fn advance(&mut self, now: u32, window: u32) {
        while self
            .pending
            .front()
            .is_some_and(|event| now.wrapping_sub(event.frame) as i32 >= 0)
        {
            let event = self.pending.pop_front().expect("front was present");
            self.apply(event);
            if self.incomplete {
                return;
            }
        }
        self.finished.retain(|note| {
            let age = now.wrapping_sub(note.end.expect("finished note has an end"));
            age < window
        });
    }

    /// Iterate over retained finished notes and currently active notes.
    pub fn notes(&self) -> impl Iterator<Item = &Note> {
        self.finished.iter().chain(self.active.values())
    }

    /// Report whether the accumulated state has been invalidated.
    pub fn incomplete(&self) -> bool {
        self.incomplete
    }

    /// Discard all accumulated state and reject subsequent events.
    pub fn mark_incomplete(&mut self) {
        self.pending.clear();
        self.active.clear();
        self.finished.clear();
        self.previous_pitches.clear();
        self.incomplete = true;
    }

    fn apply(&mut self, timed: TimedEvent) {
        let channel = match &timed.event {
            StateEvent::KeyOn { channel, .. }
            | StateEvent::KeyOff { channel }
            | StateEvent::ToneChange { channel, .. } => *channel,
        };
        if matches!(
            (timed.chip, channel),
            (ChipId::Vsu, 5) | (ChipId::GbDmg, 3) | (ChipId::NesApu, 3 | 4)
        ) {
            return;
        }
        let voice = (timed.chip, timed.instance, channel);
        match timed.event {
            StateEvent::KeyOff { .. } => self.end(voice, timed.frame),
            StateEvent::KeyOn { tone, .. } => {
                self.end(voice, timed.frame);
                if let Some(pitch) = tone.freq_hz.and_then(frequency_to_pitch) {
                    self.begin(voice, pitch, timed.frame, timed.lane_base, timed.lanes);
                }
            }
            StateEvent::ToneChange { tone, .. } => {
                let pitch = tone.freq_hz.and_then(frequency_to_pitch);
                if self.active.get(&voice).map(|note| note.pitch) != pitch {
                    self.end(voice, timed.frame);
                    if let Some(pitch) = pitch {
                        self.begin(voice, pitch, timed.frame, timed.lane_base, timed.lanes);
                    }
                }
            }
        }
        if self.finished.len() + self.active.len() > MAX_NOTES {
            self.mark_incomplete();
        }
    }

    fn begin(
        &mut self,
        voice: (ChipId, u8, u8),
        pitch: u8,
        frame: u32,
        lane_base: u16,
        lanes: u16,
    ) {
        let previous_pitch = self.previous_pitches.insert(voice, pitch);
        self.active.insert(
            voice,
            Note {
                id: self.next_id,
                pitch,
                previous_pitch,
                channel: voice.2,
                lane: lane_base + u16::from(voice.2),
                lanes,
                start: frame,
                end: None,
            },
        );
        self.next_id = self.next_id.wrapping_add(1);
    }

    fn end(&mut self, voice: (ChipId, u8, u8), frame: u32) {
        if let Some(mut note) = self.active.remove(&voice) {
            note.end = Some(frame);
            self.finished.push_back(note);
        }
    }
}

fn frequency_to_pitch(frequency: f32) -> Option<u8> {
    if !frequency.is_finite() || frequency <= 0.0 {
        return None;
    }
    let pitch = 69.0 + 12.0 * (frequency / 440.0).log2();
    (0.0..=127.0).contains(&pitch).then(|| pitch.round() as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chipstream::sequencer::{
        S98Sequencer, S98SequencerOptions, VgmSequencer, XgmSequencer, XgmSequencerOptions,
    };
    use soundlog::chip::{Ym2151Spec, event::ToneInfo, state::Ym2151State};
    use soundlog::s98::{
        S98Builder, S98Command, S98Device, S98DeviceType, S98Header, S98Port, S98Version,
    };
    use soundlog::xgm::{XgmBuilder, XgmCommand, XgmTiming, XgmTrack};

    #[test]
    fn mdx_preview_and_duration_match_playback_with_pdx() {
        use chipstream::sequencer::{MdxSequencer, PlaybackDuration};
        let mdx = include_bytes!("../../chipstream/crates/chipstream/assets/mdx/mdx_fm_loop.mdx");
        let pdx = include_bytes!("../../chipstream/crates/chipstream/assets/mdx/mdx_fm_loop.pdx");
        let mut player =
            MdxSequencer::from_mdx(mdx.to_vec(), Some(pdx.to_vec()), 48_000, 256, mdx_options())
                .unwrap();
        while player.render().unwrap().is_some() {}
        let expected = player.position_frames() as u32;
        let mut preview =
            Preview::new_with_format(mdx, Some(pdx), SongFormat::Mdx, 48_000).unwrap();
        let snapshot = preview.scan(0, expected + 48_000).unwrap();
        assert!(snapshot.done);
        assert!(!snapshot.notes.is_empty());
        assert_eq!(snapshot.end_frame, Some(expected));
        assert_eq!(
            crate::song::measure_duration_with_format(mdx, Some(pdx), SongFormat::Mdx, 48_000)
                .unwrap(),
            PlaybackDuration::Finite(expected)
        );
    }

    #[test]
    fn mdx_preview_tracks_notes_in_keyboard_range() {
        use soundlog::mdx::command::{MdxNote, MdxPan, MdxVoiceOrPcmBank};
        use soundlog::mdx::document::MdxBuilder;
        use soundlog::mdx::tone::{MdxOperator, MdxTone};

        let mut builder = MdxBuilder::new();
        builder
            .append_tone(MdxTone {
                voice_number: 0,
                con: 7,
                fl: 0,
                op: 0x78,
                operators: [MdxOperator {
                    ar: 31,
                    rr: 15,
                    ml: 1,
                    ..Default::default()
                }; 4],
            })
            .add_mdx_command(0, MdxVoiceOrPcmBank { value: 0 })
            .add_mdx_command(0, MdxPan::Center)
            .add_mdx_command(
                0,
                MdxNote {
                    note: 0x98,
                    length: 100,
                },
            );
        let mdx = builder.finalize().unwrap().to_bytes().unwrap();
        let snapshot = Preview::new_with_format(&mdx, None, SongFormat::Mdx, 48_000)
            .unwrap()
            .scan(0, 9 * 48_000)
            .unwrap();
        assert!(
            snapshot.notes.iter().any(|note| {
                (21..=108).contains(&note.pitch) && note.end.is_some_and(|end| end > note.start)
            }),
            "{:?}",
            snapshot.notes
        );
    }

    #[test]
    fn mdx_pcm_bank_produces_audio_and_matching_duration() {
        use chipstream::sequencer::{MdxSequencer, PlaybackDuration};
        use soundlog::mdx::command::{MdxAdpcmOrNoiseFrequency, MdxNote, MdxPan};
        use soundlog::mdx::document::MdxBuilder;
        use soundlog::mdx::pdx::PdxBuilder;

        let mut mdx = MdxBuilder::new();
        mdx.set_pdx_name(Some("pcm.pdx"))
            .add_mdx_command(8, MdxAdpcmOrNoiseFrequency { value: 4 })
            .add_mdx_command(8, MdxPan::Center)
            .add_mdx_command(
                8,
                MdxNote {
                    note: 0x80,
                    length: 16,
                },
            );
        let mdx = mdx.finalize().unwrap().to_bytes().unwrap();
        let mut pdx = PdxBuilder::new();
        pdx.set_sample(0, 0, vec![0x71; 300]).unwrap();
        let pdx = pdx.finalize().to_bytes();
        let mut player =
            MdxSequencer::from_mdx(mdx.clone(), Some(pdx.clone()), 48_000, 256, mdx_options())
                .unwrap();
        let mut peak = 0.0_f32;
        while let Some(block) = player.render().unwrap() {
            for sample in block.frames().iter().flatten() {
                peak = peak.max(sample.abs());
            }
        }
        assert!(peak > 0.001, "MDX PDX playback was silent");
        let expected = player.position_frames() as u32;
        let preview = Preview::new_with_format(&mdx, Some(&pdx), SongFormat::Mdx, 48_000)
            .unwrap()
            .scan(0, 9 * 48_000)
            .unwrap();
        assert_eq!(preview.end_frame, Some(expected));
        assert_eq!(
            crate::song::measure_duration_with_format(&mdx, Some(&pdx), SongFormat::Mdx, 48_000)
                .unwrap(),
            PlaybackDuration::Finite(expected)
        );
    }

    #[test]
    fn generated_formats_match_sequencer_loop_and_fade_duration() {
        let mut xgm = XgmBuilder::new(XgmTiming::Ntsc);
        xgm.add_track(XgmTrack {
            commands: vec![
                XgmCommand::Psg(vec![0x84, 0x10, 0x90]),
                XgmCommand::Frame,
                XgmCommand::Psg(vec![0x9f]),
                XgmCommand::Frame,
                XgmCommand::Loop(0),
            ],
            gd3: None,
        });
        let xgm = xgm.finalize().unwrap();
        let xgm_bytes = xgm.to_bytes().unwrap();
        let mut xgm_player = XgmSequencer::new(
            xgm,
            48_000,
            256,
            XgmSequencerOptions {
                playback: PLAYBACK_OPTIONS.playback,
                ..Default::default()
            },
        )
        .unwrap();
        while xgm_player.render().unwrap().is_some() {}

        let mut header = S98Header::new(S98Version::V3);
        header
            .devices
            .push(S98Device::new(S98DeviceType::Ym2151, 3_579_545));
        let mut s98 = S98Builder::new(header);
        s98.mark_loop();
        for (register, value) in [(0x28, 0x4a), (0x08, 0x78)] {
            s98.push(S98Command::Write {
                device: 0,
                port: S98Port::Normal,
                register,
                value,
            });
        }

        s98.push(S98Command::Wait(2));
        s98.push(S98Command::Write {
            device: 0,
            port: S98Port::Normal,
            register: 0x08,
            value: 0,
        });
        s98.push(S98Command::Wait(2));
        let s98 = s98.finalize().unwrap();
        let s98_bytes = s98.to_bytes().unwrap();
        let mut s98_player = S98Sequencer::new(
            s98,
            48_000,
            256,
            S98SequencerOptions {
                playback: PLAYBACK_OPTIONS.playback,
                ..Default::default()
            },
        )
        .unwrap();
        while s98_player.render().unwrap().is_some() {}

        for (data, expected_frames) in [
            (xgm_bytes, xgm_player.position_frames()),
            (s98_bytes, s98_player.position_frames()),
        ] {
            let mut preview = Preview::new(&data, 48_000).unwrap();
            let snapshot = preview.scan(0, 4 * 48_000).unwrap();
            assert!(snapshot.done);
            assert!(!snapshot.notes.is_empty());
            assert_eq!(
                sample_to_frame(preview.elapsed.get(), 48_000).unwrap() as usize,
                expected_frames
            );
            assert_eq!(
                crate::song::measure_duration(&data, 48_000).unwrap(),
                chipstream::sequencer::PlaybackDuration::Finite(expected_frames as u32)
            );
        }
    }

    #[test]
    fn s98_ay_tone_is_visible_and_audible() {
        for kind in [S98DeviceType::Ay8910, S98DeviceType::Ym2149] {
            let mut header = S98Header::new(S98Version::V3);
            header.devices.push(S98Device::new(kind, 1_789_773));
            let mut builder = S98Builder::new(header);
            for (register, value) in [(0, 0x34), (1, 1), (7, 0x3e), (8, 15)] {
                builder.push(S98Command::Write {
                    device: 0,
                    port: S98Port::Normal,
                    register,
                    value,
                });
            }
            builder.push(S98Command::Wait(200));
            let document = builder.finalize().unwrap();
            let mut preview = Preview::new(&document.to_bytes().unwrap(), 48_000).unwrap();
            let snapshot = preview.scan(0, 4 * 48_000).unwrap();
            assert!(!snapshot.notes.is_empty());
            let mut factories = chipstream::sequencer::ChipFactoryRegistry::new();
            crate::song::register_ay8910_factory(&mut factories);
            let mut player = S98Sequencer::new_with_factories(
                document,
                48_000,
                256,
                Default::default(),
                factories,
            )
            .unwrap();
            let mut audible = false;
            while let Some(block) = player.render().unwrap() {
                audible |= block.frames().iter().any(|frame| frame[0].abs() > 0.0001);
            }
            assert!(audible, "{kind:?}: {} frames", player.position_frames());
        }
    }

    #[test]
    fn focused_keys_ignore_other_lanes_even_for_overlapping_pitches() {
        let note = |pitch, lane, start, end| Note {
            id: u64::from(lane),
            pitch,
            previous_pitch: None,
            channel: lane as u8,
            lane,
            lanes: 12,
            start,
            end: Some(end),
        };
        let notes = [note(60, 1, 0, 20), note(60, 9, 5, 15), note(64, 1, 0, 20)];
        let origin = u32::MAX - 2;
        let now = origin.wrapping_add(10);
        assert_eq!(key_channels(&notes, now, origin, None)[60], Some(1));
        let focused = key_channels(&notes, now, origin, Some(9));
        assert_eq!(focused[60], Some(9));
        assert_eq!(focused[64], None);
        assert_eq!(
            key_channels(&notes, origin.wrapping_add(16), origin, Some(9))[60],
            None
        );
        assert_eq!(key_channels(&notes, now, origin, None)[64], Some(1));
    }

    #[test]
    fn focused_range_includes_current_and_upcoming_notes_only() {
        let note = |pitch, lane, start, end| Note {
            id: u64::from(pitch),
            pitch,
            previous_pitch: None,
            channel: lane as u8,
            lane,
            lanes: 12,
            start,
            end: Some(end),
        };
        let notes = [
            note(48, 1, 0, 10),
            note(72, 1, 12, 15),
            note(30, 1, 20, 25),
            note(100, 2, 0, 15),
            note(120, 1, 0, 15),
        ];
        let origin = u32::MAX - 2;
        let range = |lane, frame, window| {
            focused_pitch_range(
                &notes,
                lane,
                origin.wrapping_add(frame),
                origin,
                window,
                21..=108,
            )
        };
        assert_eq!(range(1, 5, 10), Some((48, 72)));
        assert_eq!(range(1, 10, 4), Some((72, 72)));
        assert_eq!(range(1, 15, 4), None);
        assert_eq!(range(2, 5, 10), Some((100, 100)));
        assert_eq!(range(3, 5, 10), None);
    }

    fn sequencer_notes(data: &[u8]) -> Vec<Note> {
        let roll = Rc::new(RefCell::new(PianoRoll::default()));
        let mut sequencer = VgmSequencer::from_vgm(data, 48_000, 256, PLAYBACK_OPTIONS).unwrap();
        assert_ne!(sequencer.track_state_with_voice_clocks::<Ym2151State>(), 0);
        let callback_roll = Rc::clone(&roll);
        sequencer.on_write::<Ym2151Spec, _>(move |instance, _, frame, changes| {
            if let Some(changes) = changes {
                for event in changes {
                    callback_roll.borrow_mut().record(TimedEvent {
                        frame: u32::try_from(frame).unwrap(),
                        chip: ChipId::Ym2151,
                        instance: instance as u8,
                        lane_base: u16::from(instance as u8) * 8,
                        lanes: 8,
                        event,
                    });
                }
            }
        });
        while sequencer.render().unwrap().is_some() {}
        let end = u32::try_from(sequencer.position_frames()).unwrap();
        drop(sequencer);
        Rc::try_unwrap(roll)
            .unwrap_or_else(|_| panic!("callback is still active"))
            .into_inner()
            .finish_analysis(end)
            .unwrap()
    }

    #[test]
    fn analysis_matches_sequencer_with_and_without_loop() {
        let mut data = include_bytes!("../assets/vgm/nanodrive-theme.vgm").to_vec();
        let mut single_pass_notes = 0;
        for looping in [false, true] {
            if looping {
                let offset = u32::from_le_bytes(data[0x34..0x38].try_into().unwrap());
                let loop_offset = 0x34 + offset - 0x1c;
                data[0x1c..0x20].copy_from_slice(&loop_offset.to_le_bytes());
                data[0x7e] = 0xff;
            }
            let mut preview = Preview::new(&data, 48_000).unwrap();
            let snapshot = preview.scan(0, i32::MAX as u32).unwrap();
            let mut sequencer =
                VgmSequencer::from_vgm(data.as_slice(), 48_000, 256, PLAYBACK_OPTIONS).unwrap();
            while sequencer.render().unwrap().is_some() {}
            assert_eq!(
                snapshot.end_frame.unwrap() as usize,
                sequencer.position_frames(),
                "looping={looping}"
            );
            assert_eq!(
                crate::song::measure_duration(&data, 48_000)
                    .unwrap()
                    .finite_frames(),
                snapshot.end_frame,
                "looping={looping}"
            );
            let mut actual = snapshot.notes;
            let mut expected = sequencer_notes(&data);
            actual.sort_unstable_by_key(|note| note.id);
            expected.sort_unstable_by_key(|note| note.id);
            assert!(!actual.is_empty());
            if looping {
                assert!(actual.len() > single_pass_notes);
            } else {
                single_pass_notes = actual.len();
            }
            assert_eq!(actual.len(), expected.len(), "looping={looping}");
            for (actual, expected) in actual.iter().zip(&expected) {
                assert_eq!(
                    (actual.id, actual.pitch, actual.channel),
                    (expected.id, expected.pitch, expected.channel),
                    "looping={looping}"
                );
                // Sequencer callbacks include chip write pacing; the preview uses VGM time.
                assert!(
                    actual.start.abs_diff(expected.start) <= 96
                        && actual.end.unwrap().abs_diff(expected.end.unwrap()) <= 96,
                    "looping={looping}, actual={actual:?}, expected={expected:?}"
                );
            }
        }
    }

    #[test]
    fn preview_tracks_two_traversals_and_the_fadeout() {
        let mut data =
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/ym2151_a4.vgm").to_vec();
        let loop_offset = 0x34 + u32::from_le_bytes(data[0x34..0x38].try_into().unwrap()) - 0x1c;
        data[0x1c..0x20].copy_from_slice(&loop_offset.to_le_bytes());
        data[0x7e] = 0xff;
        let mut preview = Preview::new(&data, 48_000).unwrap();
        let snapshot = preview.scan(0, 4 * 48_000).unwrap();
        assert!(snapshot.done);
        let traversal = u64::from(u32::from_le_bytes(data[0x18..0x1c].try_into().unwrap()));
        assert_eq!(preview.elapsed.get(), 2 * traversal + 2 * VGM_SAMPLE_RATE);
        assert!(snapshot.notes.iter().any(|note| note.start > 2 * 48_000));
        let mut actual = snapshot.notes;
        let mut expected = sequencer_notes(&data);
        actual.sort_unstable_by_key(|note| note.id);
        expected.sort_unstable_by_key(|note| note.id);
        assert_eq!(actual.len(), expected.len());
        for (actual, expected) in actual.iter().zip(&expected) {
            assert_eq!(
                (actual.pitch, actual.channel),
                (expected.pitch, expected.channel)
            );
            assert!(actual.start.abs_diff(expected.start) <= 96);
            assert!(actual.end.unwrap().abs_diff(expected.end.unwrap()) <= 96);
        }
    }

    #[test]
    fn preview_scans_a_window_and_discards_old_notes() {
        let data = include_bytes!("../assets/vgm/nanodrive-theme.vgm");
        let mut preview = Preview::new(data, 48_000).unwrap();
        let first = preview.scan(0, 6 * 48_000).unwrap();
        assert!(!first.done);
        assert!(!first.notes.is_empty());
        assert!(preview.elapsed.get() < u64::from(7 * 44_100_u32));
        let second = preview.scan(48_000, 6 * 48_000).unwrap();
        assert!(!second.done);
        assert!(second.notes.iter().all(|note| note.end.unwrap() >= 48_000));
        assert!(second.notes.iter().any(|note| note.start > 6 * 48_000));
    }

    #[test]
    fn preview_tracks_multiple_pitched_chip_fixtures() {
        let fixtures: &[&[u8]] = &[
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/ym2151_a4.vgm"),
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/ym2612_a4.vgm"),
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/sn76489_a4.vgm"),
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/ym2203_fm_a4.vgm"),
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/ym2203_psg_a4.vgm"),
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/ym2413_fm_a4.vgm"),
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/ym2608_fm_a4.vgm"),
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/ym2608_psg_a4.vgm"),
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/ym2610b_fm_a4.vgm"),
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/ym2610b_psg_a4.vgm"),
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/ym3526_fm_a4.vgm"),
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/y8950_fm_a4.vgm"),
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/ym3812_fm_a4.vgm"),
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/ymf262_fm_a4.vgm"),
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/ymf278b_fm_a4.vgm"),
        ];
        for (index, data) in fixtures.iter().enumerate() {
            let mut preview = Preview::new(data, 48_000).unwrap();
            let snapshot = preview.scan(0, 48_000 * 3).unwrap();
            assert!(snapshot.done);
            assert!(snapshot.has_pitched_chip);
            assert!(
                snapshot.notes.iter().any(|note| note.pitch == 69),
                "fixture {index}: {:?}",
                snapshot.notes
            );
        }
    }

    #[test]
    fn preview_initializes_nes_channels_and_honors_explicit_writes() {
        use soundlog::{
            chip::NesApuSpec,
            vgm::{VgmBuilder, command::WaitSamples},
        };

        for instance in [Instance::Primary, Instance::Secondary] {
            for initially_disabled in [false, true] {
                let mut builder = VgmBuilder::new();
                builder.register_chip(Chip::NesApu, Instance::Primary, 1_789_773);
                if instance == Instance::Secondary {
                    builder.register_chip(Chip::NesApu, Instance::Secondary, 1_789_773);
                }
                let write = |builder: &mut VgmBuilder, register, value| {
                    builder.add_chip_write(instance, NesApuSpec { register, value });
                };
                if initially_disabled {
                    write(&mut builder, 0x15, 0);
                }
                write(&mut builder, 2, 0xfd);
                write(&mut builder, 3, 0);
                builder.add_vgm_command(WaitSamples(4410));
                if initially_disabled {
                    write(&mut builder, 0x15, 1);
                }
                builder.add_vgm_command(WaitSamples(4410));
                write(&mut builder, 0x15, 0);
                builder.add_vgm_command(WaitSamples(100));
                let data = Vec::<u8>::try_from(builder.finalize()).unwrap();

                let mut preview = Preview::new(&data, 44_100).unwrap();
                let early = preview.scan(0, 1000).unwrap();
                assert_eq!(
                    early.notes.len(),
                    usize::from(!initially_disabled),
                    "{instance:?}, initially_disabled={initially_disabled}"
                );
                let snapshot = preview.scan(0, 44_100).unwrap();
                assert_eq!(snapshot.notes.len(), 1);
                let note = &snapshot.notes[0];
                assert_eq!(note.pitch, 69);
                assert_eq!(note.channel, 0);
                assert_eq!(note.lane, u16::from(instance as u8) * 6);
                assert_eq!(note.start, if initially_disabled { 4410 } else { 0 });
                assert_eq!(note.end, Some(8820));
            }
        }
    }

    #[test]
    fn preview_tracks_dual_psg_and_respects_clock_divider() {
        let mut data =
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/sn76489_a4.vgm").to_vec();
        let clock = u32::from_le_bytes(data[0x0c..0x10].try_into().unwrap()) | (1 << 30);
        data[0x0c..0x10].copy_from_slice(&clock.to_le_bytes());
        data.splice(0xee..0xee, [0x30, 0x8e, 0x30, 0x0f, 0x30, 0x90]);
        let end = data.len() - 1;
        data.splice(end..end, [0x30, 0x9f]);
        let length = u32::try_from(data.len() - 4).unwrap();
        data[4..8].copy_from_slice(&length.to_le_bytes());
        let sources = voice_layout(&VgmHeader::from_bytes(&data).unwrap()).unwrap();
        assert_eq!(
            sources
                .iter()
                .map(|source| (source.id, source.instance, source.lane_base))
                .collect::<Vec<_>>(),
            [
                (ChipId::Sn76489, Instance::Primary, 0),
                (ChipId::Sn76489, Instance::Secondary, 4)
            ]
        );
        let mut preview = Preview::new(&data, 48_000).unwrap();
        let snapshot = preview.scan(0, 3 * 48_000).unwrap();
        assert!(
            snapshot
                .notes
                .iter()
                .any(|note| note.pitch == 69 && note.lane == 0)
        );
        assert!(
            snapshot
                .notes
                .iter()
                .any(|note| note.pitch == 69 && note.lane == 4)
        );

        data[0x2b] |= 1 << 3;
        let mut preview = Preview::new(&data, 48_000).unwrap();
        let snapshot = preview.scan(0, 3 * 48_000).unwrap();
        assert!(
            snapshot
                .notes
                .iter()
                .any(|note| note.pitch == 105 && note.lane == 0)
        );
        assert!(
            snapshot
                .notes
                .iter()
                .any(|note| note.pitch == 105 && note.lane == 4)
        );
    }

    #[test]
    fn preview_tracks_simultaneous_different_chips() {
        let mut data =
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/ym2612_a4.vgm").to_vec();
        let psg = include_bytes!("../../chipstream/crates/chipstream/assets/vgm/sn76489_a4.vgm");
        data[0x0c..0x10].copy_from_slice(&psg[0x0c..0x10]);
        data.splice(0xe8..0xe8, [0x50, 0x8e, 0x50, 0x0f, 0x50, 0x90]);
        let end = data.len() - 1;
        data.splice(end..end, [0x50, 0x9f]);
        let length = u32::try_from(data.len() - 4).unwrap();
        data[4..8].copy_from_slice(&length.to_le_bytes());
        let sources = voice_layout(&VgmHeader::from_bytes(&data).unwrap()).unwrap();
        assert_eq!(
            sources
                .iter()
                .map(|source| (source.id, source.instance, source.lane_base))
                .collect::<Vec<_>>(),
            [
                (ChipId::Sn76489, Instance::Primary, 0),
                (ChipId::Ym2612, Instance::Primary, 4)
            ]
        );
        let mut preview = Preview::new(&data, 48_000).unwrap();
        let snapshot = preview.scan(0, 3 * 48_000).unwrap();
        assert!(
            snapshot
                .notes
                .iter()
                .any(|note| note.pitch == 69 && note.lane == 0)
        );
        assert!(
            snapshot
                .notes
                .iter()
                .any(|note| note.pitch == 69 && note.lane == 4)
        );
    }

    #[test]
    fn preview_rejects_invalid_input_and_frame_overflow() {
        assert!(Preview::new(&[], 48_000).is_err());
        assert!(Preview::new(include_bytes!("../assets/vgm/nanodrive-theme.vgm"), 0).is_err());
        assert_eq!(sample_to_frame(44_100, 48_000), Some(48_000));
        assert_eq!(sample_to_frame(u64::MAX, 48_000), None);
    }

    fn key_on(frame: u32, instance: u8, frequency: f32) -> TimedEvent {
        TimedEvent {
            frame,
            chip: ChipId::Ym2151,
            instance,
            lane_base: u16::from(instance) * 8,
            lanes: 16,
            event: StateEvent::KeyOn {
                channel: 0,
                tone: ToneInfo::new(0, 0, Some(frequency)),
            },
        }
    }

    #[test]
    fn waits_for_output_position_and_handles_counter_wrap() {
        let mut roll = PianoRoll::default();
        roll.push(key_on(u32::MAX - 2, 0, 440.0));
        roll.push(TimedEvent {
            frame: 3,
            event: StateEvent::KeyOff { channel: 0 },
            ..key_on(3, 0, 440.0)
        });
        roll.advance(u32::MAX - 3, 100);
        assert_eq!(roll.notes().count(), 0);
        roll.advance(0, 100);
        let note = roll.notes().next().unwrap();
        assert_eq!((note.pitch, note.end), (69, None));
        roll.advance(3, 100);
        assert_eq!(roll.notes().next().unwrap().end, Some(3));
        roll.advance(104, 100);
        assert_eq!(roll.notes().count(), 0);
    }

    #[test]
    fn tracks_instances_and_invalidates_state_on_overflow() {
        let mut roll = PianoRoll::default();
        roll.push(key_on(0, 0, 440.0));
        roll.push(key_on(0, 1, 220.0));
        roll.advance(0, 100);
        assert_eq!(roll.notes().count(), 2);
        roll.mark_incomplete();
        roll.push(key_on(1, 0, 440.0));
        roll.advance(1, 100);
        assert!(roll.incomplete());
        assert_eq!(roll.notes().count(), 0);
    }

    #[test]
    fn retains_8192_notes_and_invalidates_on_overflow() {
        let mut roll = PianoRoll::default();
        for frame in 0..8192 {
            roll.record(key_on(frame, 0, 440.0));
        }
        assert!(!roll.incomplete());
        assert_eq!(roll.notes().count(), 8192);

        roll.record(key_on(8192, 0, 440.0));
        assert!(roll.incomplete());
        assert_eq!(roll.notes().count(), 0);
    }

    #[test]
    fn separates_chips_and_instances_and_excludes_noise() {
        let mut roll = PianoRoll::default();
        roll.record(key_on(0, 0, 440.0));
        roll.record(key_on(0, 1, 220.0));
        roll.record(TimedEvent {
            chip: ChipId::Ym2612,
            lane_base: 16,
            lanes: 22,
            ..key_on(0, 0, 330.0)
        });
        for (chip, channel) in [
            (ChipId::Vsu, 5),
            (ChipId::GbDmg, 3),
            (ChipId::NesApu, 3),
            (ChipId::NesApu, 4),
        ] {
            roll.record(TimedEvent {
                chip,
                event: StateEvent::KeyOn {
                    channel,
                    tone: ToneInfo::new(0, 0, Some(440.0)),
                },
                ..key_on(0, 0, 440.0)
            });
        }
        roll.record(TimedEvent {
            chip: ChipId::Ym2612,
            event: StateEvent::KeyOff { channel: 0 },
            ..key_on(10, 0, 330.0)
        });
        let notes: Vec<_> = roll.notes().collect();
        assert_eq!(notes.len(), 3);
        assert!(
            notes
                .iter()
                .any(|note| note.lane == 16 && note.end == Some(10))
        );
        assert!(
            notes
                .iter()
                .any(|note| note.lane == 0 && note.end.is_none())
        );
        assert!(
            notes
                .iter()
                .any(|note| note.lane == 8 && note.end.is_none())
        );
    }

    #[test]
    fn splits_sustained_notes_when_pitch_changes() {
        let mut roll = PianoRoll::default();
        roll.push(key_on(10, 0, 440.0));
        roll.push(TimedEvent {
            frame: 20,
            event: StateEvent::ToneChange {
                channel: 0,
                tone: ToneInfo::new(0, 0, Some(880.0)),
            },
            ..key_on(20, 0, 440.0)
        });
        roll.advance(20, 100);
        let notes: Vec<_> = roll.notes().collect();
        assert_eq!(notes.len(), 2);
        assert!(
            notes
                .iter()
                .any(|note| note.pitch == 69 && note.end == Some(20))
        );
        assert!(
            notes
                .iter()
                .any(|note| note.pitch == 81 && note.end.is_none())
        );
    }

    #[test]
    fn analysis_retains_future_notes_and_closes_sustained_notes() {
        let mut roll = PianoRoll::default();
        roll.record(key_on(10, 0, 440.0));
        roll.record(TimedEvent {
            frame: 20,
            event: StateEvent::KeyOff { channel: 0 },
            ..key_on(20, 0, 440.0)
        });
        roll.record(key_on(30, 0, 880.0));
        let notes = roll.finish_analysis(50).unwrap();
        assert_eq!(notes.len(), 2);
        assert_eq!((notes[0].start, notes[0].end), (10, Some(20)));
        assert_eq!((notes[1].start, notes[1].end), (30, Some(50)));
    }

    #[test]
    fn previous_pitch_survives_pruning_and_is_independent_per_voice() {
        let mut roll = PianoRoll::default();
        roll.record(key_on(0, 0, 440.0));
        roll.record(key_on(5, 1, 220.0));
        roll.record(key_on(10, 0, 880.0));
        roll.prune(11);
        roll.record(key_on(20, 0, 440.0));
        let notes = roll.finish_analysis(30).unwrap();
        let note = notes.iter().find(|note| note.start == 20).unwrap();
        assert_eq!(note.previous_pitch, Some(81));
        let other = notes.iter().find(|note| note.lane == 8).unwrap();
        assert_eq!(other.previous_pitch, None);
    }

    #[test]
    fn future_offsets_clip_at_playhead_and_window_and_handle_wrap() {
        let note = Note {
            id: 0,
            pitch: 69,
            previous_pitch: None,
            channel: 0,
            lane: 0,
            lanes: 8,
            start: 10,
            end: Some(40),
        };
        assert_eq!(future_offsets(&note, 5, 0, 20), Some((5, 20)));
        assert_eq!(future_offsets(&note, 25, 0, 20), Some((0, 15)));
        assert_eq!(future_offsets(&note, 41, 0, 20), None);
        assert_eq!(future_offsets(&note, 0, 0, 5), None);
        assert_eq!(future_offsets(&note, 4, u32::MAX - 5, 20), Some((0, 20)));
        assert_eq!(future_offsets(&note, u32::MAX - 5, 4, 20), Some((20, 20)));
    }
}
