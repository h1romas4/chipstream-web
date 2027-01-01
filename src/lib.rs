//! Shared song analysis and practice logic for the ChipStream web player.

use std::time::Duration;

use chipstream::sequencer::{PlaybackOptions, VgmSequencerOptions};

#[cfg(test)]
extern crate self as chipstream_web;

#[cfg(test)]
mod background;
#[cfg(test)]
mod gain;
#[cfg(test)]
mod input;
#[cfg(test)]
mod lane_layout;
#[cfg(test)]
mod mute;
#[cfg(test)]
mod mute_tests;
pub mod piano_roll;
#[cfg(test)]
mod playlist;
pub mod practice;
pub mod sfx;
pub mod song;

/// Colors used by piano-roll lanes and their channel controls, in sRGB.
pub const VOICE_COLORS: [[f32; 3]; 8] = [
    [0.22, 0.95, 0.85],
    [0.26, 0.61, 1.0],
    [0.68, 0.45, 1.0],
    [1.0, 0.48, 0.69],
    [1.0, 0.73, 0.35],
    [0.53, 0.93, 0.48],
    [0.40, 0.80, 1.0],
    [0.90, 0.57, 0.95],
];

const FADEOUT_SECONDS: u64 = 2;
const LOOP_BASE: i8 = 0;
const LOOP_MODIFIER: u8 = 0x10;
/// Playback options shared by the demo and its piano-roll preview.
pub const PLAYBACK_OPTIONS: VgmSequencerOptions = VgmSequencerOptions {
    playback: PlaybackOptions {
        loop_count: Some(2),
        fadeout: Some(Duration::from_secs(FADEOUT_SECONDS)),
        max_document_commands: Some(soundlog::DEFAULT_MAX_DOCUMENT_COMMANDS),
    },
    loop_base: Some(LOOP_BASE),
    loop_modifier: Some(LOOP_MODIFIER),
    pwm_compatibility: true,
    external_roms: Vec::new(),
};
