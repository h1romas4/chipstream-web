//! Adapt chip mute policies and voice focus to the panel's rows.
//!
//! A row represents a mute group, which can contain several piano-roll voices.
//! The shared policy is also passed to chip factories, so panel changes affect
//! playback without rebuilding the sequencer. Voice focus is a separate UI
//! selection and does not change the mute or solo policy.

use std::sync::Arc;

use chipstream::{
    chip::{ChipError, GbDmg, Huc6280, MutedChip, NesApu, Pokey, Vsu},
    sequencer::{
        ChipBackendSettings, ChipFactoryRegistry,
        channel_mute::{StandardChannelMute, fm_channels, mask_channels},
    },
};
use chipstream_bevy::{Chip, Instance};
use chipstream_web::piano_roll::voice_layout;
use soundlog::vgm::VgmHeader;

/// One visible mute/solo control and the voices belonging to its group.
#[derive(Clone, PartialEq, Eq)]
pub struct Row {
    /// Chip model and instance controlled by this row.
    pub chip: Chip,
    /// Instance number within the chip model.
    pub instance: Instance,
    /// First channel in the group, used to address the mute policy.
    pub channel: u8,
    /// First piano-roll lane belonging to this chip instance.
    pub lane_base: u16,
    /// Bit mask of the channels represented by this row.
    pub group: u64,
    /// Whether the group is explicitly muted.
    pub muted: bool,
    /// Whether the group is explicitly soloed.
    pub soloed: bool,
    /// Whether the group is reserved for rhythm mode.
    pub rhythm: bool,
}

/// Connect the active song's mute policy to cached panel rows and voice focus.
#[derive(Default)]
pub struct MutePanel {
    /// Policy shared with the sequencer's chip backends.
    policy: Arc<StandardChannelMute>,
    /// Supported chip instances and their first piano-roll lanes.
    sources: Vec<(Chip, Instance, u16)>,
    /// Most recently generated rows, including current policy state.
    rendered: Vec<Row>,
    /// Selected piano-roll lane, independent of mute and solo.
    focused: Option<u16>,
}

impl MutePanel {
    /// Initialize the panel for a song with a new, empty mute policy.
    pub fn set_song(&mut self, header: &VgmHeader) -> Result<(), String> {
        self.set_song_with_policy(header, Arc::new(StandardChannelMute::default()))
    }

    /// Initialize rows with a policy already attached to a scheduled song.
    ///
    /// Replacing the song clears voice focus; unsupported chip types do not
    /// receive mute rows.
    pub fn set_song_with_policy(
        &mut self,
        header: &VgmHeader,
        policy: Arc<StandardChannelMute>,
    ) -> Result<(), String> {
        self.policy = policy;
        self.focused = None;
        self.sources = voice_layout(header)?
            .into_iter()
            .filter_map(|source| {
                mask_channels(&source.chip)
                    .map(|_| (source.chip, source.instance, source.lane_base))
            })
            .collect();
        self.rendered.clear();
        self.render(true)
    }

    /// Clone the shared policy handle for sequencer construction.
    pub fn policy(&self) -> Arc<StandardChannelMute> {
        Arc::clone(&self.policy)
    }

    /// Return the selected global piano-roll lane, if any.
    pub fn focused(&self) -> Option<u16> {
        self.focused
    }

    /// Return the cached rows from the most recent render.
    pub fn rows(&self) -> &[Row] {
        &self.rendered
    }

    /// Toggle focus on one voice contained in the indexed group.
    ///
    /// The channel is local to the row's chip instance, not a global lane.
    pub fn toggle_focus(&mut self, index: usize, channel: u8) -> Result<(), String> {
        let row = self.rendered.get(index).ok_or("Unknown channel control")?;
        if channel >= 64 || row.group & (1_u64 << channel) == 0 {
            return Err("Invalid voice control".into());
        }
        let lane = row.lane_base + u16::from(channel);
        self.focused = if self.focused == Some(lane) {
            None
        } else {
            Some(lane)
        };
        Ok(())
    }

    /// Create a fresh policy while retaining the user's mute/solo selections.
    pub fn restart(&mut self) {
        let policy = Arc::new(StandardChannelMute::default());
        policy.copy_selections_from(&self.policy);
        self.policy = policy;
    }

    /// Toggle solo when `solo` is true, or mute otherwise, and refresh rows.
    ///
    /// Rhythm-mode groups cannot be changed through these controls.
    pub fn toggle(&mut self, index: usize, solo: bool) -> Result<(), String> {
        let row = self.rendered.get(index).ok_or("Unknown channel control")?;
        if self
            .policy
            .rhythm_channel(&row.chip, row.instance, row.channel)
        {
            return Err("Rhythm mode cannot be muted or soloed".into());
        }
        let changed = if solo {
            self.policy.set_soloed(
                &row.chip,
                row.instance,
                row.channel,
                !self.policy.is_soloed(&row.chip, row.instance, row.channel),
            )
        } else {
            self.policy.set_muted(
                &row.chip,
                row.instance,
                row.channel,
                !self.policy.is_muted(&row.chip, row.instance, row.channel),
            )
        };
        if !changed {
            return Err("Invalid channel control".into());
        }
        self.render(false)
    }

    /// Rebuild rows from the current policy, including dynamic channel groups.
    ///
    /// `force` replaces the cached rows even when their values are unchanged.
    pub fn render(&mut self, force: bool) -> Result<(), String> {
        let mut rows = Vec::new();
        for (chip, instance, lane_base) in &self.sources {
            let count = mask_channels(chip).ok_or("Unsupported channel source")?;
            for channel in 0..count {
                let group = self
                    .policy
                    .channel_group(chip, *instance, channel)
                    .ok_or("Invalid channel group")?;
                if group.trailing_zeros() != u32::from(channel) {
                    continue;
                }
                rows.push(Row {
                    chip: chip.clone(),
                    instance: *instance,
                    channel,
                    lane_base: *lane_base,
                    group,
                    muted: self.policy.is_muted(chip, *instance, channel),
                    soloed: self.policy.is_soloed(chip, *instance, channel),
                    rhythm: self.policy.rhythm_channel(chip, *instance, channel),
                });
            }
        }
        if !force && rows == self.rendered {
            return Ok(());
        }
        self.rendered = rows;
        Ok(())
    }
}

/// Format a row's chip-specific channel name, including grouped channels.
pub fn channel_label(row: &Row) -> String {
    let chip = &row.chip;
    let channel = row.channel;
    if matches!(
        (chip, channel),
        (Chip::Sn76489, 3) | (Chip::Vsu, 5) | (Chip::GbDmg, 3) | (Chip::NesApu, 3)
    ) {
        return "Noise".into();
    }
    if *chip == Chip::NesApu && channel == 4 {
        return "DMC".into();
    }
    if *chip == Chip::NesApu && channel == 5 {
        return "FDS".into();
    }
    let channels = (0..64)
        .filter(|ch| row.group & (1_u64 << ch) != 0)
        .map(|ch| (ch + 1).to_string())
        .collect::<Vec<_>>()
        .join("+");
    if *chip == Chip::Ymf271 {
        format!("Slot {channels}")
    } else if let Some(fm) = fm_channels(chip) {
        if channel >= fm {
            format!("SSG {}", channel - fm + 1)
        } else {
            format!("FM {channels}")
        }
    } else if matches!(chip, Chip::Sn76489 | Chip::Ay8910) {
        format!("Tone {channels}")
    } else {
        format!("CH {channels}")
    }
}

/// Register playback backends that share the panel's channel-mute policy.
///
/// The AY factory selects an appropriate native backend; fallback factories
/// wrap the supported native chips in `MutedChip`.
pub fn register_factories(factories: &mut ChipFactoryRegistry, policy: Arc<StandardChannelMute>) {
    chipstream_web::song::register_ay8910_factory(factories);
    macro_rules! register {
        ($id:ident, $chip:ident, $constructor:ident) => {{
            let policy = Arc::clone(&policy);
            factories.register_fallback(Chip::$id, move |config| {
                Ok(Box::new(MutedChip::new(
                    $chip::$constructor(config.clock())?,
                    config.instance(),
                    policy.clone(),
                )))
            });
        }};
    }

    register!(Vsu, Vsu, new);
    register!(Huc6280, Huc6280, new);
    register!(Pokey, Pokey, for_vgm);
    register!(GbDmg, GbDmg, new);
    factories.register_fallback(Chip::NesApu, move |config| {
        let chip = match config.settings() {
            ChipBackendSettings::Standard => NesApu::new(config.clock())?,
            ChipBackendSettings::NesApuFds => NesApu::with_fds(config.clock())?,
            _ => {
                return Err(ChipError::InvalidConfiguration {
                    chip: Chip::NesApu,
                    reason: "unsupported NES APU settings",
                });
            }
        };
        Ok(Box::new(MutedChip::new(
            chip,
            config.instance(),
            policy.clone(),
        )))
    });
}
