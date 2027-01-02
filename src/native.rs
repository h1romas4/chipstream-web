//! Native window input and file I/O.

use std::path::PathBuf;

use bevy::{
    prelude::*,
    tasks::IoTaskPool,
    window::{FileDragAndDrop, PrimaryWindow},
};
use chipstream_bevy::OutputControl;

use crate::{Controls, Player, SongState, input::PointerTarget};

/// Queue command-line files through the same loading path as a file drop.
pub(super) fn queue_startup_files(controls: &Controls, paths: impl IntoIterator<Item = PathBuf>) {
    controls.drop_files(paths.into_iter().map(File).collect());
}

/// Bevy creates the mixer's sink in PostUpdate only if a device is available.
pub(super) fn check_output(sinks: Query<&AudioSink>, mut player: NonSendMut<Player>) {
    if sinks.is_empty() && player.state != SongState::Failed {
        crate::fail(
            &mut player,
            "Audio output unavailable. Check your default audio device and restart.".into(),
        );
    }
}

/// winit 0.30 emits file drops on X11 but not Wayland. Keep a reference to
/// the window until the Wayland worker has stopped.
#[cfg(target_os = "linux")]
pub(super) fn wayland_drops(
    window: Single<(Entity, Ref<bevy::window::RawHandleWrapper>), With<PrimaryWindow>>,
    mut bridge: Local<Option<(guth_wayland_dnd::FileDnd, bevy::window::RawHandleWrapper)>>,
    mut drops: MessageWriter<FileDragAndDrop>,
    player: NonSend<Player>,
) {
    use bevy::winit::WINIT_WINDOWS;
    use guth_wayland_dnd::{DndEvent, FileDnd};
    use raw_window_handle::RawDisplayHandle;

    let (entity, handle) = window.into_inner();
    if handle.is_added() && matches!(handle.get_display_handle(), RawDisplayHandle::Wayland(_)) {
        let worker = WINIT_WINDOWS
            .with_borrow(|windows| FileDnd::attach(&**windows.get_window(entity)?, || {}));
        let Some(worker) = worker else {
            let error = "Could not initialize Wayland file drops";
            crate::report_error(error);
            *player.controls.error.borrow_mut() = Some(error.into());
            return;
        };
        *bridge = Some((worker, (*handle).clone()));
    }
    let Some((worker, _)) = bridge.as_ref() else {
        return;
    };
    for event in worker.poll() {
        match event {
            DndEvent::Dropped { paths, .. } => {
                drops.write_batch(
                    paths
                        .into_iter()
                        .map(|path_buf| FileDragAndDrop::DroppedFile {
                            window: entity,
                            path_buf,
                        }),
                );
            }
            DndEvent::DropFailed { reason } | DndEvent::WorkerUnavailable { reason } => {
                crate::report_error(&reason);
                *player.controls.error.borrow_mut() = Some(reason);
            }
            _ => {}
        }
    }
}

pub(super) fn input(
    window: Single<(Entity, &Window), With<PrimaryWindow>>,
    mut drops: MessageReader<FileDragAndDrop>,
    keys: Res<ButtonInput<KeyCode>>,
    mouse: Res<ButtonInput<MouseButton>>,
    player: NonSend<Player>,
    output: Res<OutputControl>,
) {
    let controls = &player.controls;
    let (entity, window) = window.into_inner();
    let files = drops
        .read()
        .filter_map(|event| match event {
            FileDragAndDrop::DroppedFile { window, path_buf } if *window == entity => {
                Some(File(path_buf.clone()))
            }
            _ => None,
        })
        .collect();
    controls.drop_files(files);
    if controls.loading_file.get() {
        return;
    }
    if mouse.just_pressed(MouseButton::Left)
        && let Some(position) = window.cursor_position()
    {
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
        if crate::chrome::contains_pointer(
            position,
            window,
            bevy_window_chrome::primary_window_is_maximized(entity),
        ) {
            return;
        }
        match controls.pointer_target(position) {
            PointerTarget::Panel => return,
            PointerTarget::Practice => {
                controls.practice_tap.set(true);
                return;
            }
            PointerTarget::Start | PointerTarget::Scene => {
                controls.panel_has_focus.set(false);
                controls.clear_panel_focus.set(true);
                if crate::input::pointer_starts_or_resumes(
                    controls.running.get(),
                    controls.ended.get(),
                ) {
                    controls.toggle_audio(&output);
                }
                return;
            }
        }
    }
    if controls.panel_has_focus.get() {
        return;
    }
    if keys.just_pressed(KeyCode::Space) {
        controls.toggle_audio(&output);
    } else if keys.just_pressed(KeyCode::ArrowRight)
        && controls.has_next.get()
        && !keys.any_pressed([
            KeyCode::ControlLeft,
            KeyCode::ControlRight,
            KeyCode::ShiftLeft,
            KeyCode::ShiftRight,
            KeyCode::AltLeft,
            KeyCode::AltRight,
            KeyCode::SuperLeft,
            KeyCode::SuperRight,
        ])
    {
        controls.request_next(&output);
    }
}

#[derive(Clone)]
pub(super) struct File(PathBuf);

impl File {
    pub(super) fn name(&self) -> String {
        self.0
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }

    pub(super) async fn size(&self) -> Result<u64, String> {
        let path = self.0.clone();
        IoTaskPool::get()
            .spawn(async move {
                std::fs::metadata(&path)
                    .map(|metadata| metadata.len())
                    .map_err(|error| format!("Could not inspect {}: {error}", path.display()))
            })
            .await
    }
}

pub(super) async fn read_file(file: &File) -> Result<Vec<u8>, String> {
    let path = file.0.clone();
    IoTaskPool::get()
        .spawn(async move {
            std::fs::read(&path)
                .map_err(|error| format!("Could not read {}: {error}", path.display()))
        })
        .await
}

/// Keep the player's Rc controls on the main thread; only disk I/O leaves it.
pub(super) fn spawn_local(task: impl Future<Output = ()> + 'static) {
    IoTaskPool::get().spawn_local(task).detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loading::read_song;
    use bevy::tasks::{TaskPool, block_on};

    #[test]
    fn startup_files_use_drop_loading_and_preserve_order_and_companions() {
        let controls = Controls::default();
        queue_startup_files(
            &controls,
            [
                "/music/second.VGZ",
                "/music/cover.png",
                "/music/first.mdx",
                "/music/bank.PDX",
                "/music/ym2608_adpcm_rom.bin",
                "/music/yrw801.rom",
            ]
            .map(PathBuf::from),
        );
        let files = controls.dropped_files.take().unwrap();
        assert_eq!(
            files.into_iter().map(|file| file.0).collect::<Vec<_>>(),
            [
                "/music/second.VGZ",
                "/music/first.mdx",
                "/music/bank.PDX",
                "/music/ym2608_adpcm_rom.bin",
                "/music/yrw801.rom"
            ]
            .map(PathBuf::from)
        );
        assert!(controls.loading_file.get());
        assert!(!controls.enabled.get());
    }

    #[test]
    fn no_startup_files_keeps_the_default_song() {
        let controls = Controls::default();
        queue_startup_files(&controls, []);
        assert!(controls.dropped_files.borrow().is_none());
        assert!(!controls.loading_file.get());
    }

    #[test]
    fn a_new_drop_supersedes_pending_work_and_preserves_file_order() {
        let controls = Controls::default();
        controls.enabled.set(true);
        controls.next_requested.set(true);
        *controls.dropped_file.borrow_mut() = Some(("old.vgm".into(), Err("stale".into())));
        let generation = controls.file_generation.get();
        controls.drop_files(vec![File("cover.png".into())]);
        assert_eq!(controls.file_generation.get(), generation);
        assert!(controls.enabled.get());

        controls.drop_files(
            [
                "2.VGZ",
                "cover.png",
                "1.mdx",
                "bank.PDX",
                "ym2608_adpcm_rom.bin",
            ]
            .map(|name| File(name.into()))
            .into(),
        );
        assert_ne!(controls.file_generation.get(), generation);
        assert!(controls.dropped_file.borrow().is_none());
        assert!(!controls.next_requested.get());
        assert!(controls.loading_file.get());
        assert!(!controls.enabled.get());
        let files = controls.dropped_files.take().unwrap();
        assert_eq!(
            files.iter().map(File::name).collect::<Vec<_>>(),
            ["2.VGZ", "1.mdx", "bank.PDX", "ym2608_adpcm_rom.bin"]
        );
    }

    #[test]
    fn native_mdx_requires_the_named_bank_in_the_drop() {
        IoTaskPool::get_or_init(TaskPool::new);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../chipstream/crates/chipstream/assets/mdx");
        let song = File(dir.join("mdx_fm_loop.mdx"));
        let bank = File(dir.join("mdx_fm_loop.pdx"));
        let error = block_on(read_song(&song, &[], None, None)).err().unwrap();
        assert!(error.contains("mdx_fm_loop.pdx"));
        let loaded = block_on(read_song(&song, &[bank], None, None)).unwrap();
        assert!(loaded.header().unwrap().okim6258_clock > 0);
    }

    #[test]
    fn native_vgm_retains_the_dropped_ymf278b_rom() {
        IoTaskPool::get_or_init(TaskPool::new);
        let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../chipstream/crates/chipstream/assets/vgm");
        let song = File(assets.join("ymf278b_fm_a4.vgm"));
        let rom = File(assets.join("ym2151_a4.vgm"));
        let expected = std::fs::read(&rom.0).unwrap();
        let loaded = block_on(read_song(&song, &[], None, Some(&rom))).unwrap();
        assert_eq!(loaded.ymf278b_rom.as_deref(), Some(expected.as_slice()));
    }
}
