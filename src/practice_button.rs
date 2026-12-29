//! Touch-friendly W control displayed while a voice is focused.

use bevy::{input::InputSystems, prelude::*};
use chipstream_web::VOICE_COLORS;

use crate::Player;

/// Install the touch control and synchronize its hit area with browser input.
pub struct PracticeButtonPlugin;

impl Plugin for PracticeButtonPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<PracticeTap>()
            .add_systems(Startup, setup)
            .add_systems(
                PreUpdate,
                collect_tap
                    .after(InputSystems)
                    .before(crate::update_effects),
            )
            .add_systems(Update, update.after(crate::update_playback))
            .add_systems(PostUpdate, update_bounds.after(bevy::ui::UiSystems::Layout));
    }
}

/// Touch input consumed by both practice judgment and effect playback.
#[derive(Resource, Default)]
pub struct PracticeTap {
    /// Whether the practice button was tapped in this frame.
    pub pressed: bool,
}

/// Visual fade, tap flash, and lane color of the circular control.
#[derive(Component, Default)]
struct PracticeButton {
    opacity: f32,
    flash: f32,
    color: Option<[f32; 3]>,
}

/// Text belonging to the practice button.
#[derive(Component)]
struct PracticeButtonLabel;

/// Create the initially hidden, non-pickable practice button.
fn setup(mut commands: Commands) {
    commands
        .spawn((
            PracticeButton::default(),
            Node {
                position_type: PositionType::Absolute,
                right: px(24),
                bottom: px(24),
                width: px(96),
                height: px(96),
                display: Display::None,
                flex_direction: FlexDirection::Column,
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                border: UiRect::all(px(2)),
                border_radius: BorderRadius::MAX,
                ..default()
            },
            BackgroundColor(Color::NONE),
            BorderColor::all(Color::NONE),
            BoxShadow::new(Color::NONE, px(0), px(0), px(0), px(24)),
            Pickable::IGNORE,
            ZIndex(20),
        ))
        .with_children(|parent| {
            for (label, size) in [("W", 24.0), ("TAP", 10.0)] {
                parent.spawn((
                    PracticeButtonLabel,
                    Text::new(label),
                    TextFont {
                        font_size: size.into(),
                        ..default()
                    },
                    TextColor(Color::NONE),
                    Pickable::IGNORE,
                ));
            }
        });
}

/// Transfer the browser's pending tap into the current Bevy frame.
pub(super) fn collect_tap(player: NonSend<Player>, mut tap: ResMut<PracticeTap>) {
    tap.pressed = player.controls.practice_tap.replace(false);
}

/// Fade and recolor the button for the focused lane and tap feedback.
fn update(
    player: NonSend<Player>,
    tap: Res<PracticeTap>,
    time: Res<Time>,
    mut button: Query<(
        &mut PracticeButton,
        &mut Node,
        &mut BackgroundColor,
        &mut BorderColor,
        &mut BoxShadow,
    )>,
    mut labels: Query<&mut TextColor, With<PracticeButtonLabel>>,
) {
    let Ok((mut button, mut node, mut background, mut border, mut shadow)) = button.single_mut()
    else {
        return;
    };
    let focused = player.controls.mute.borrow().focused();
    let delta = time.delta_secs();
    if let Some(lane) = focused {
        let target = VOICE_COLORS[usize::from(lane) % VOICE_COLORS.len()];
        if button.opacity == 0.0 {
            button.color = Some(target);
        }
        let color = button.color.get_or_insert(target);
        let blend = 1.0 - (-delta / 0.15).exp();
        for (component, target) in color.iter_mut().zip(target) {
            *component += (target - *component) * blend;
        }
    }
    button.opacity =
        (button.opacity + (if focused.is_some() { delta } else { -delta }) / 0.3).clamp(0.0, 1.0);
    if tap.pressed {
        button.flash = 1.0;
    } else {
        button.flash = (button.flash - delta * 4.0).max(0.0);
    }
    let alpha = button.opacity * button.opacity * (3.0 - 2.0 * button.opacity);
    node.display = if focused.is_some() || alpha > 0.0 {
        Display::Flex
    } else {
        Display::None
    };
    let [r, g, b] = button.color.unwrap_or(VOICE_COLORS[0]);
    background.0 = Color::srgba(r, g, b, alpha * (0.18 + 0.16 * button.flash));
    *border = BorderColor::all(Color::srgba(
        r + (1.0 - r) * 0.3,
        g + (1.0 - g) * 0.3,
        b + (1.0 - b) * 0.3,
        alpha * (0.45 + 0.35 * button.flash),
    ));
    shadow.0[0].color = Color::srgba(r, g, b, alpha * (0.12 + 0.12 * button.flash));
    for mut color in &mut labels {
        color.0 = Color::srgba(
            r + (1.0 - r) * 0.8,
            g + (1.0 - g) * 0.8,
            b + (1.0 - b) * 0.8,
            alpha * 0.9,
        );
    }
}

/// Publish the circular logical-screen hit area after UI layout.
fn update_bounds(
    player: NonSend<Player>,
    button: Query<(&ComputedNode, &UiGlobalTransform), With<PracticeButton>>,
) {
    let area = if player.controls.mute.borrow().focused().is_some() {
        button.single().ok().and_then(|(node, transform)| {
            let scale = node.inverse_scale_factor();
            let size = node.size() * scale;
            let radius = size.x.min(size.y) * 0.5;
            (radius > 0.0).then_some((transform.translation * scale, radius))
        })
    } else {
        None
    };
    player.controls.practice_tap_area.set(area);
}
