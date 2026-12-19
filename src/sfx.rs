//! YM2149 register-write sequences for the W/A/S/D sound effects.

use bevy::input::{ButtonInput, keyboard::KeyCode};
use chipstream_bevy::ChipRegisterWrite;
use soundlog::chip::Ay8910Spec;

/// YM2149 clock used by the independent effect channel.
pub const YM2149_CLOCK: u32 = 1_789_772;

/// One of the four effect patterns selected by keyboard or touch input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sound {
    Up,
    Left,
    Down,
    Right,
}

/// Allow effects before playback and after completion, but not during a pause.
pub fn effects_allowed(
    song_started: bool,
    song_running: bool,
    song_ended: bool,
    output_paused: bool,
) -> bool {
    !output_paused && (!song_started || song_running || song_ended)
}

/// Select the first newly pressed W/A/S/D key, treating touch as W.
pub fn pressed_sound(keys: &ButtonInput<KeyCode>, w_tap: bool) -> Option<Sound> {
    [
        (KeyCode::KeyW, Sound::Down),
        (KeyCode::KeyA, Sound::Left),
        (KeyCode::KeyS, Sound::Up),
        (KeyCode::KeyD, Sound::Right),
    ]
    .into_iter()
    .find_map(|(key, sound)| {
        (keys.just_pressed(key) || (key == KeyCode::KeyW && w_tap)).then_some(sound)
    })
}

/// Build output-frame-relative YM2149 writes ending with the channel silenced.
pub fn writes(sound: Sound, sample_rate: u32) -> Vec<(u32, ChipRegisterWrite)> {
    let steps: &[(u32, u16, u8)] = match sound {
        Sound::Up => &[(0, 254, 12), (45, 190, 10), (100, 151, 7)],
        Sound::Left => &[(0, 380, 12), (55, 508, 9), (110, 640, 6)],
        Sound::Down => &[(0, 214, 11), (55, 170, 10), (110, 143, 8)],
        Sound::Right => &[(0, 160, 12), (60, 127, 10), (120, 160, 7)],
    };
    let mut result = Vec::with_capacity(steps.len() * 3 + 4);
    let mut write = |ms: u32, register, value| {
        let frame = (u64::from(sample_rate) * u64::from(ms) / 1000) as u32;
        result.push((
            frame,
            ChipRegisterWrite::Ay8910(Ay8910Spec { register, value }),
        ));
    };
    write(0, 8, 0);
    write(0, 6, 5);
    write(0, 7, 0x3e);
    for &(ms, period, volume) in steps {
        write(ms, 0, period as u8);
        write(ms, 1, (period >> 8) as u8);
        write(ms, 8, volume);
    }
    write(180, 8, 0);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use chipstream::chip::{SoundChip, YmfmChip};

    #[test]
    fn effects_do_not_resume_a_paused_output() {
        assert!(effects_allowed(false, false, false, false));
        assert!(effects_allowed(true, true, false, false));
        assert!(!effects_allowed(true, false, false, true));
        assert!(!effects_allowed(false, false, false, true));
        assert!(!effects_allowed(true, false, false, false));
        assert!(effects_allowed(true, false, true, false));
    }

    #[test]
    fn keys_trigger_once_and_simultaneous_keys_have_stable_priority() {
        let mut keys = ButtonInput::default();
        keys.press(KeyCode::KeyS);
        keys.press(KeyCode::KeyW);
        assert_eq!(pressed_sound(&keys, false), Some(Sound::Down));
        keys.clear();
        assert_eq!(pressed_sound(&keys, false), None);
        keys.release(KeyCode::KeyW);
        keys.press(KeyCode::KeyW);
        assert_eq!(pressed_sound(&keys, false), Some(Sound::Down));
        keys.clear();
        keys.release(KeyCode::KeyS);
        keys.press(KeyCode::KeyS);
        assert_eq!(pressed_sound(&keys, false), Some(Sound::Up));
        assert_eq!(pressed_sound(&keys, true), Some(Sound::Down));
    }

    #[test]
    fn every_sound_reinitializes_the_chip_and_ends_in_silence() {
        let mut chip = YmfmChip::new_ym2149(YM2149_CLOCK, false).unwrap();
        let mut rendered = Vec::new();
        for sound in [Sound::Up, Sound::Left, Sound::Down, Sound::Right] {
            let writes = writes(sound, 48_000);
            assert_eq!(writes[0].0, 0);
            let mut samples = Vec::new();
            for (frame, write) in writes {
                chip.apply_register_write(write).unwrap();
                if frame == 0 {
                    continue;
                }
                let mut block = [0; 384];
                chip.generate(&mut block).unwrap();
                samples.extend_from_slice(&block);
            }
            assert!(samples.iter().any(|sample| *sample != 0));
            let mut tail = [1; 384];
            chip.generate(&mut tail).unwrap();
            assert!(tail.iter().all(|sample| *sample == 0));
            rendered.push(samples);
        }
        for (index, samples) in rendered.iter().enumerate() {
            assert!(rendered[index + 1..].iter().all(|other| other != samples));
        }
    }

    #[test]
    fn w_effect_plays_an_ascending_tone_without_noise() {
        let mut keys = ButtonInput::default();
        keys.press(KeyCode::KeyW);
        let sound = pressed_sound(&keys, false).unwrap();
        let mut low = 0;
        let mut periods = Vec::new();
        let mut mixer = None;
        for (_, write) in writes(sound, 48_000) {
            if let ChipRegisterWrite::Ay8910(spec) = write {
                match spec.register {
                    0 => low = spec.value,
                    1 => periods.push(u16::from(low) | (u16::from(spec.value) << 8)),
                    7 => mixer = Some(spec.value),
                    _ => {}
                }
            }
        }
        assert_eq!(mixer.unwrap() & 0x09, 0x08);
        assert!(periods.len() >= 3);
        assert!(periods.windows(2).all(|pair| pair[0] > pair[1]));
    }
}
