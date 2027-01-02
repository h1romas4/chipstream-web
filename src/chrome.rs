//! Native title bar and window controls.

use bevy::prelude::*;
#[cfg(any(target_os = "windows", target_os = "linux"))]
use bevy_window_chrome::{CaptionFont, resize_edge_overlay};
use bevy_window_chrome::{
    WindowChromePlugin, WindowChromeTheme, primary_window_attributes, spawn_window_title_bar,
};

pub(super) struct ChromePlugin;

impl Plugin for ChromePlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(WindowChromePlugin::new(WindowChromeTheme {
            title_bar_height: crate::CHROME_HEIGHT,
            window_background: Color::srgb(0.025, 0.045, 0.075),
            linux_corner_radius: 0.0,
            ..default()
        }))
        .add_systems(Startup, setup);
    }
}

pub(super) fn window_attributes() -> Window {
    let window = primary_window_attributes();
    #[cfg(target_os = "linux")]
    {
        Window {
            transparent: false,
            composite_alpha_mode: bevy::window::CompositeAlphaMode::Auto,
            ..window
        }
    }
    #[cfg(not(target_os = "linux"))]
    window
}

fn setup(
    mut commands: Commands,
    theme: Res<WindowChromeTheme>,
    #[cfg(any(target_os = "windows", target_os = "linux"))] font: Res<CaptionFont>,
) {
    let mut slot = None;
    commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                width: percent(100),
                height: px(theme.title_bar_height),
                ..default()
            },
            GlobalZIndex(100),
            Pickable::IGNORE,
        ))
        .with_children(|parent| {
            slot = Some(spawn_window_title_bar(
                parent,
                &theme,
                #[cfg(any(target_os = "windows", target_os = "linux"))]
                &font,
            ));
        });
    if let Some(slot) = slot {
        commands.entity(slot).with_children(|parent| {
            parent.spawn((
                Text::new("ChipStream Player"),
                TextFont {
                    font_size: 13.0.into(),
                    ..default()
                },
                TextColor(Color::srgb(0.80, 0.88, 0.92)),
                Node {
                    margin: UiRect::left(px(14)),
                    align_self: AlignSelf::Center,
                    ..default()
                },
                Pickable::IGNORE,
            ));
        });
    }
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    commands.spawn((resize_edge_overlay(), GlobalZIndex(101)));
}

pub(super) fn contains_pointer(position: Vec2, _window: &Window, _maximized: bool) -> bool {
    if position.y < crate::CHROME_HEIGHT {
        return true;
    }
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        let edge = 8.0;
        if _window.resizable
            && !_maximized
            && _window.mode == bevy::window::WindowMode::Windowed
            && (position.x < edge
                || position.y >= _window.height() - edge
                || position.x >= _window.width() - edge)
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_bar_is_not_scene_input() {
        let window = Window::default();
        assert!(contains_pointer(Vec2::new(100.0, 0.0), &window, false));
        assert!(!contains_pointer(Vec2::new(100.0, 100.0), &window, false));
    }

    #[cfg(any(target_os = "windows", target_os = "linux"))]
    #[test]
    fn resize_edges_only_block_scene_input_when_active() {
        let mut window = Window::default();
        let edge = Vec2::new(1.0, 100.0);
        assert!(contains_pointer(edge, &window, false));
        assert!(!contains_pointer(edge, &window, true));
        window.resizable = false;
        assert!(!contains_pointer(edge, &window, false));
    }
}
