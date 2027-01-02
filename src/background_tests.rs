use super::*;
use bevy::{MinimalPlugins, app::App, asset::AssetPlugin, audio::AudioPlugin};
use chipstream_bevy::{Chipstream, ChipstreamPlugin, Instance, PlaybackClock};
use soundlog::vgm::{VgmBuilder, command::WaitSamples};
use std::{
    thread,
    time::{Duration, Instant},
};

fn song() -> Arc<LoadedSong> {
    let mut builder = VgmBuilder::new();
    builder.add_vgm_command(WaitSamples(4_410));
    Arc::new(LoadedSong {
        data: Vec::<u8>::try_from(builder.finalize()).unwrap().into(),
        pdx: None,
        ym2608_rom: None,
        ymf278b_rom: None,
        format: SongFormat::Vgm,
    })
}

fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for playlist worker"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn supplied_rom_is_configured_for_present_chips_only() {
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        AssetPlugin::default(),
        AudioPlugin::default(),
    ));
    app.add_plugins(ChipstreamPlugin);
    let controller = app.world().resource::<Chipstream>().song_controller();
    let events = controller.subscribe().unwrap();
    for present in [false, true] {
        let mut builder = VgmBuilder::new();
        if present {
            builder.register_chip(Chip::Ymf278b, Instance::Primary, 33_868_800);
        }
        builder.add_vgm_command(WaitSamples(4410));
        let song = LoadedSong {
            data: Vec::<u8>::try_from(builder.finalize()).unwrap().into(),
            pdx: None,
            ym2608_rom: None,
            ymf278b_rom: Some(Arc::from([])),
            format: SongFormat::Vgm,
        };
        let channel = controller
            .play_configured_with_factories(&song.chip_song().unwrap(), 0.5, |_| {}, |_| Ok(()))
            .unwrap();
        let mut observed = false;
        wait_until(|| {
            if let Ok(Some(event)) = events.try_recv() {
                match event {
                    PlaybackEvent::Started {
                        channel: started, ..
                    } if started == channel => {
                        assert!(!present);
                        observed = true;
                    }
                    PlaybackEvent::Error {
                        channel: Some(failed),
                        message,
                        ..
                    } if failed == channel => {
                        assert!(present);
                        assert!(message.contains("external ROM is empty"));
                        observed = true;
                    }
                    _ => {}
                }
            }
            observed
        });
    }
}

#[test]
fn supplied_rom_starts_with_player_factories() {
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        AssetPlugin::default(),
        AudioPlugin::default(),
    ));
    app.add_plugins(ChipstreamPlugin);
    let controller = app.world().resource::<Chipstream>().song_controller();
    let events = controller.subscribe().unwrap();
    for (chip, clock) in [(Chip::Ym2608, 8_000_000), (Chip::Ymf278b, 33_868_800)] {
        let mut builder = VgmBuilder::new();
        builder.register_chip(chip.clone(), Instance::Primary, clock);
        builder.add_vgm_command(WaitSamples(4410));
        let song = LoadedSong {
            data: Vec::<u8>::try_from(builder.finalize()).unwrap().into(),
            pdx: None,
            ym2608_rom: (chip == Chip::Ym2608).then(|| Arc::from([0x77; 8192])),
            ymf278b_rom: (chip == Chip::Ymf278b).then(|| Arc::from([0x55; 512])),
            format: SongFormat::Vgm,
        };
        let channel = controller
            .play_configured_with_factories(
                &song.chip_song().unwrap(),
                0.5,
                |factories| {
                    mute::register_factories(factories, Arc::new(StandardChannelMute::default()))
                },
                |_| Ok(()),
            )
            .unwrap();
        wait_until(|| match events.try_recv() {
            Ok(Some(PlaybackEvent::Started {
                channel: started, ..
            })) if started == channel => true,
            Ok(Some(PlaybackEvent::Error {
                channel: Some(failed),
                message,
                ..
            })) if failed == channel => panic!("{message}"),
            _ => false,
        });
    }
}

#[test]
fn schedules_and_cancels_without_bevy_updates() {
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        AssetPlugin::default(),
        AudioPlugin::default(),
    ));
    app.add_plugins(ChipstreamPlugin);
    let controller = app.world().resource::<Chipstream>().song_controller();
    let events = controller.subscribe().unwrap();
    let observer = controller.subscribe().unwrap();
    let first = song();
    first.header().unwrap();
    let current = controller
        .play_configured_with_factories(&first.chip_song().unwrap(), 0.5, |_| {}, |_| Ok(()))
        .unwrap();
    let mut origin = None;
    wait_until(|| {
        if let Ok(Some(PlaybackEvent::Started { channel, frame })) = observer.try_recv()
            && channel == current
        {
            origin = Some(frame);
        }
        origin.is_some()
    });
    let counter = app.world().resource::<PlaybackClock>().counter();
    let (background, mut requests, files) = Background::start(
        controller,
        events,
        current,
        Arc::clone(&first),
        0,
        1,
        counter,
        GainValues::default(),
        0,
    )
    .unwrap();
    let mut gains = GainValues::default();
    gains.master = 1.5;
    let part = gain::GainPart::controls(&Chip::Sn76489)[0].0;
    gains.chips.insert((Chip::Sn76489, part), 0.5);
    background.set_gains(&gains, 7).unwrap();
    wait_until(|| requests.try_recv().is_ok());
    let next = song();
    files
        .send(("next.vgm".into(), Ok(Arc::clone(&next))))
        .unwrap();
    let mut scheduled = None;
    let mut measured = None;
    wait_until(|| {
        for message in background.take_messages().unwrap() {
            match message {
                Message::Duration(channel, duration) if channel == current => {
                    measured = Some(duration)
                }
                Message::Scheduled(track) => scheduled = Some(track),
                Message::Error(error) => panic!("{error}"),
                _ => {}
            }
        }
        scheduled.is_some()
    });
    let track = scheduled.unwrap();
    assert_eq!(track.name, "next.vgm");
    assert_eq!(track.index, 1);
    assert_eq!(track.duration, 4_800);
    assert_eq!(track.gain_revision, 7);
    assert!(Arc::ptr_eq(&track.song, &next));
    assert_eq!(measured, Some(4_800));
    assert_eq!(track.origin, origin.unwrap().wrapping_add(4_800 + GAP));
    assert!(!track.status.finished.load(Ordering::Acquire));
    assert!(!track.policy.is_muted(&Chip::Sn76489, Instance::Primary, 0));
    wait_until(|| track.status.prepared.load(Ordering::Acquire));
    wait_until(|| background.cancel(Some(current)).unwrap());
    wait_until(|| {
        matches!(
            observer.try_recv(),
            Ok(Some(PlaybackEvent::Stopped(channel))) if channel == track.channel
        )
    });
}

#[test]
fn reports_loader_errors_without_bevy_updates() {
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        AssetPlugin::default(),
        AudioPlugin::default(),
    ));
    app.add_plugins(ChipstreamPlugin);
    let controller = app.world().resource::<Chipstream>().song_controller();
    let events = controller.subscribe().unwrap();
    let first = song();
    let current = controller
        .play_configured_with_factories(&first.chip_song().unwrap(), 0.5, |_| {}, |_| Ok(()))
        .unwrap();
    let counter = app.world().resource::<PlaybackClock>().counter();
    let (background, mut requests, files) = Background::start(
        controller,
        events,
        current,
        first,
        0,
        1,
        counter,
        GainValues::default(),
        0,
    )
    .unwrap();
    wait_until(|| requests.try_recv().is_ok());
    files
        .send(("broken.vgm".into(), Err("bad file".into())))
        .unwrap();
    let mut error = None;
    wait_until(|| {
        for message in background.take_messages().unwrap() {
            if let Message::Error(message) = message {
                error = Some(message);
            }
        }
        error.is_some()
    });
    assert_eq!(error.as_deref(), Some("broken.vgm: bad file"));
    wait_until(|| background.cancel(Some(current)).unwrap());
}
