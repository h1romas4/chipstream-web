//! Native window input and file I/O.

use std::path::PathBuf;

use bevy::{prelude::*, tasks::IoTaskPool, window::PrimaryWindow};
use chipstream_bevy::OutputControl;

use crate::{Player, SongState, input::PointerTarget};

/// Bevy creates the mixer's sink in PostUpdate only if a device is available.
pub(super) fn check_output(sinks: Query<&AudioSink>, mut player: NonSendMut<Player>) {
    if sinks.is_empty() && player.state != SongState::Failed {
        crate::fail(
            &mut player,
            "Audio output unavailable. Check your default audio device and restart.".into(),
        );
    }
}

pub(super) fn input(
    window: Single<&Window, With<PrimaryWindow>>,
    keys: Res<ButtonInput<KeyCode>>,
    mouse: Res<ButtonInput<MouseButton>>,
    player: NonSend<Player>,
    output: Res<OutputControl>,
) {
    let controls = &player.controls;
    if mouse.just_pressed(MouseButton::Left)
        && let Some(position) = window.cursor_position()
    {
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
    if !controls.panel_has_focus.get() && keys.just_pressed(KeyCode::Space) {
        controls.toggle_audio(&output);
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
