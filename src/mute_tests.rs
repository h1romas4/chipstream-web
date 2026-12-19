use chipstream::sequencer::ChipFactoryRegistry;
use soundlog::vgm::VgmHeader;

use crate::mute::{MutePanel, channel_label, register_factories};

#[test]
fn panel_tracks_policy_and_focus_without_a_document() {
    let header =
        VgmHeader::from_bytes(include_bytes!("../assets/vgm/nanodrive-theme.vgm")).unwrap();
    let mut panel = MutePanel::default();
    panel.set_song(&header).unwrap();
    let row = panel.rows().first().unwrap().clone();
    assert!(!channel_label(&row).is_empty());

    panel.toggle_focus(0, row.channel).unwrap();
    assert_eq!(
        panel.focused(),
        Some(row.lane_base + u16::from(row.channel))
    );
    assert!(panel.toggle_focus(usize::MAX, 0).is_err());
    panel.toggle(0, false).unwrap();
    assert!(panel.rows()[0].muted);

    assert!(
        panel
            .policy()
            .set_soloed(&row.chip, row.instance, row.channel, true)
    );
    panel.render(false).unwrap();
    assert!(panel.rows()[0].soloed);
    panel.restart();
    assert!(
        panel
            .policy()
            .is_muted(&row.chip, row.instance, row.channel)
    );
    assert!(
        panel
            .policy()
            .is_soloed(&row.chip, row.instance, row.channel)
    );

    let mut factories = ChipFactoryRegistry::new();
    register_factories(&mut factories, panel.policy());
    panel.set_song(&header).unwrap();
    assert_eq!(panel.focused(), None);
    assert!(!panel.rows()[0].muted);
    assert!(!panel.rows()[0].soloed);
}
