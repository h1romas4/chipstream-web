//! Master, chip, and native-output gain settings shared by playback and the UI.

use std::collections::HashMap;

use chipstream_bevy::{Chip, NativeOutput, SequencerAccess, SequencerOperationResult};
use soundlog::vgm::VgmHeader;

/// A whole chip or a group of native outputs controlled by one slider.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum GainPart {
    Chip,
    Fm,
    Ssg,
    Melodic,
    Rhythm,
    Main,
    Aux,
}

impl GainPart {
    /// Return the available parts and labels for a chip model.
    pub fn controls(chip: &Chip) -> &'static [(Self, &'static str)] {
        match chip {
            Chip::Ym2203 => &[(Self::Chip, "Chip"), (Self::Fm, "FM"), (Self::Ssg, "SSG")],
            Chip::Ym2608 | Chip::Ym2610b => &[
                (Self::Chip, "Chip"),
                (Self::Fm, "FM / ADPCM"),
                (Self::Ssg, "SSG"),
            ],
            Chip::Ym2413 => &[
                (Self::Chip, "Chip"),
                (Self::Melodic, "Melodic"),
                (Self::Rhythm, "Rhythm"),
            ],
            Chip::Ymf262 => &[
                (Self::Chip, "Chip"),
                (Self::Main, "A / B"),
                (Self::Aux, "C / D"),
            ],
            _ => &[(Self::Chip, "Chip")],
        }
    }

    /// Map an individual backend output to its shared UI control.
    fn for_output(chip: &Chip, output: NativeOutput) -> Option<Self> {
        match output {
            NativeOutput::Fm | NativeOutput::FmAdpcmLeft | NativeOutput::FmAdpcmRight => {
                Some(Self::Fm)
            }
            NativeOutput::SsgChannel(_) | NativeOutput::SsgMixed => Some(Self::Ssg),
            NativeOutput::Melodic => Some(Self::Melodic),
            NativeOutput::Rhythm => Some(Self::Rhythm),
            NativeOutput::Left | NativeOutput::Right if *chip == Chip::Ymf262 => Some(Self::Main),
            NativeOutput::LeftAux | NativeOutput::RightAux if *chip == Chip::Ymf262 => {
                Some(Self::Aux)
            }
            _ => None,
        }
    }
}

/// Gain snapshot passed to the audio worker and future playlist tracks.
#[derive(Clone, Debug)]
pub struct GainValues {
    /// Master multiplier applied to both song and effect channels.
    pub master: f32,
    /// Per-chip-model gains shared by all instances; missing entries mean 1.0.
    pub chips: HashMap<(Chip, GainPart), f32>,
}

impl Default for GainValues {
    fn default() -> Self {
        Self {
            master: 1.0,
            chips: HashMap::new(),
        }
    }
}

impl GainValues {
    /// Restore the master and all chip controls to unity.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Scale the song channel's default gain by the master multiplier.
    pub fn song_gain(&self) -> f32 {
        0.5 * self.master
    }

    /// Scale the effect channel's default gain by the master multiplier.
    pub fn effect_gain(&self) -> f32 {
        0.3 * self.master
    }
}

/// List chip models in header order, combining multiple instances.
pub fn song_chips(header: &VgmHeader) -> Vec<Chip> {
    let mut chips = Vec::new();
    for (_, chip, _) in header.chip_instances().0 {
        if !chips.contains(&chip) {
            chips.push(chip);
        }
    }
    chips
}

/// Apply per-chip settings; the master gain is applied to the mixer channel.
pub fn apply(sequencer: &mut SequencerAccess<'_>, values: &GainValues) -> SequencerOperationResult {
    for (chip, instance) in sequencer.chip_instances() {
        let value = |part| {
            values
                .chips
                .get(&(chip.clone(), part))
                .copied()
                .unwrap_or(1.0)
        };
        let gains: Vec<_> = sequencer
            .output_layout(chip.clone(), instance)?
            .iter()
            .map(|&output| GainPart::for_output(&chip, output).map_or(1.0, &value))
            .collect();
        sequencer.set_chip_gain(chip.clone(), instance, value(GainPart::Chip))?;
        sequencer.set_output_gains(chip, instance, &gains)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn master_scales_song_and_effect_and_defaults_restore_all_gains() {
        let mut values = GainValues::default();
        assert_eq!(values.song_gain(), 0.5);
        assert_eq!(values.effect_gain(), 0.3);
        values.master = 1.5;
        values.chips.insert((Chip::Sn76489, GainPart::Chip), 0.4);
        assert_eq!(values.song_gain(), 0.75);
        assert!((values.effect_gain() - 0.45).abs() < f32::EPSILON);
        values.master = 0.0;
        assert_eq!(values.song_gain(), 0.0);
        assert_eq!(values.effect_gain(), 0.0);
        values.reset();
        assert_eq!(values.master, 1.0);
        assert!(values.chips.is_empty());
    }

    #[test]
    fn gain_controls_cover_native_output_groups() {
        assert_eq!(
            GainPart::for_output(&Chip::Ym2203, NativeOutput::Fm),
            Some(GainPart::Fm)
        );
        assert_eq!(
            GainPart::for_output(&Chip::Ym2203, NativeOutput::SsgChannel(2)),
            Some(GainPart::Ssg)
        );
        assert_eq!(
            GainPart::for_output(&Chip::Ym2608, NativeOutput::FmAdpcmRight),
            Some(GainPart::Fm)
        );
        assert_eq!(
            GainPart::for_output(&Chip::Ym2413, NativeOutput::Rhythm),
            Some(GainPart::Rhythm)
        );
        assert_eq!(
            GainPart::for_output(&Chip::Ymf262, NativeOutput::RightAux),
            Some(GainPart::Aux)
        );
        assert_eq!(
            GainPart::for_output(&Chip::C352, NativeOutput::RightAux),
            None
        );
    }

    #[test]
    fn song_chips_include_sample_chips_and_deduplicate_instances() {
        let mut data =
            include_bytes!("../../chipstream/crates/chipstream/assets/vgm/sn76489_a4.vgm").to_vec();
        let clock = u32::from_le_bytes(data[0x0c..0x10].try_into().unwrap()) | (1 << 30);
        data[0x0c..0x10].copy_from_slice(&clock.to_le_bytes());
        data[0x98..0x9c].copy_from_slice(&1_000_000_u32.to_le_bytes());
        let header = VgmHeader::from_bytes(&data).unwrap();
        assert_eq!(song_chips(&header), [Chip::Sn76489, Chip::Okim6295]);
    }
}
