//! Bevy UI for master and chip gains, mute, solo, and voice focus.
//!
//! The panel rebuilds rows when the active chip layout changes and otherwise
//! updates their values in place. Its bounds and keyboard focus are shared
//! with the browser input handlers to avoid triggering playback controls.

use bevy::{
    input_focus::{
        InputFocus, InputFocusVisible,
        tab_navigation::{TabGroup, TabIndex},
    },
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::{
        Activate, Button as WidgetButton, ScrollArea, Slider, SliderRange, SliderStep, SliderThumb,
        SliderValue, TrackClick, ValueChange,
    },
};
use chipstream_bevy::Chip;
use chipstream_web::VOICE_COLORS;

use crate::{GainPart, GainValues, Player, mute};

/// Install panel construction, synchronization, and input-state systems.
pub struct PanelPlugin;

impl Plugin for PanelPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, setup)
            .add_systems(Update, update.after(crate::update_playback))
            .add_systems(
                PostUpdate,
                update_input_state.after(bevy::ui::UiSystems::Layout),
            );
    }
}

const PANEL_COLOR: Color = Color::srgba(0.043, 0.086, 0.137, 0.36);
const TEXT_COLOR: Color = Color::srgb(0.65, 0.73, 0.79);
const ACCENT: Color = Color::srgb(0.47, 0.89, 0.79);
const BUTTON_COLOR: Color = Color::srgba(0.16, 0.27, 0.32, 0.55);

/// Root of the scrollable gain and mute panel.
#[derive(Component)]
struct Panel;

#[derive(Component)]
struct GainBody;

#[derive(Component)]
struct MuteBody;

/// Action associated with a section heading or voice-control button.
#[derive(Component, Clone, Copy)]
enum Action {
    GainSection,
    MuteSection,
    Focus(usize, u8),
    Mute(usize),
    Solo(usize),
}

/// Master or per-chip gain controlled by a slider.
#[derive(Clone)]
enum GainTarget {
    Master,
    Chip(Chip, GainPart),
}

impl GainTarget {
    fn maximum(&self) -> f32 {
        match self {
            Self::Master => 1.5,
            Self::Chip(..) => 1.0,
        }
    }

    fn value(&self, values: &GainValues) -> f32 {
        match self {
            Self::Master => values.master,
            Self::Chip(chip, part) => values
                .chips
                .get(&(chip.clone(), *part))
                .copied()
                .unwrap_or(1.0),
        }
    }
}

#[derive(Component)]
struct GainSlider(GainTarget);

#[derive(Component)]
struct GainValue(GainTarget);

#[derive(Component)]
struct GainThumb;

#[derive(Component)]
struct SectionLabel(bool);

#[derive(Component, Default)]
struct ScrollStart(f32);

/// Cached UI layout and section visibility for incremental panel updates.
#[derive(Resource, Default)]
struct PanelState {
    /// Whether each section is collapsed.
    gain_closed: bool,
    mute_closed: bool,
    /// Gain layout revision currently represented by the panel.
    gain_layout: Option<u64>,
    /// Identity and grouping of the currently displayed mute rows.
    mute_layout: Vec<(Chip, chipstream_bevy::Instance, u8, u16, u64)>,
    /// Whether the initial mute rows have been built.
    mute_built: bool,
}

/// Create the scrollable panel and its collapsible section containers.
fn setup(mut commands: Commands) {
    commands.init_resource::<PanelState>();
    commands
        .spawn((
            Panel,
            ScrollArea,
            ScrollStart::default(),
            TabGroup::default(),
            Node {
                position_type: PositionType::Absolute,
                top: px(16),
                right: px(16),
                width: px(250),
                max_width: Val::Vw(90.0),
                max_height: Val::Vh(90.0),
                flex_direction: FlexDirection::Column,
                overflow: Overflow::scroll_y(),
                padding: UiRect::axes(px(14), px(12)),
                border_radius: BorderRadius::all(px(8)),
                ..default()
            },
            BackgroundColor(PANEL_COLOR),
            ZIndex(10),
        ))
        .observe(|_: On<PointerDragStart>, mut query: Query<(&ComputedNode, &mut ScrollStart), With<Panel>>| {
            if let Ok((node, mut start)) = query.single_mut() {
                start.0 = node.scroll_position.y * node.inverse_scale_factor;
            }
        })
        .observe(|drag: On<PointerDrag>, mut query: Query<(&ComputedNode, &ScrollStart, &mut ScrollPosition), With<Panel>>| {
            if let Ok((node, start, mut scroll)) = query.single_mut() {
                let max = ((node.content_size().y - node.size().y) * node.inverse_scale_factor).max(0.0);
                scroll.y = (start.0 - drag.distance.y).clamp(0.0, max);
            }
        })
        .with_children(|parent| {
            heading_button(parent, "CHIP GAIN", Action::GainSection);
            parent.spawn((GainBody, Node { flex_direction: FlexDirection::Column, ..default() }));
            heading_button(parent, "SOLO / MUTE", Action::MuteSection);
            parent.spawn((MuteBody, Node { flex_direction: FlexDirection::Column, ..default() }));
        });
}

fn text(value: impl Into<String>, size: f32, color: Color) -> impl Bundle {
    (
        Text::new(value),
        TextFont {
            font_size: size.into(),
            ..default()
        },
        TextColor(color),
    )
}

fn chip_heading(parent: &mut ChildSpawnerCommands, title: String, has_previous: bool) {
    if !has_previous {
        parent
            .spawn(Node {
                min_height: px(28),
                align_items: AlignItems::Center,
                ..default()
            })
            .with_children(|parent| {
                parent.spawn(text(title, 12.0, ACCENT));
            });
        return;
    }
    parent.spawn((
        text(title, 12.0, ACCENT),
        Node {
            margin: UiRect {
                top: px(8),
                bottom: px(6),
                ..default()
            },
            ..default()
        },
    ));
}

/// Add an accessible button that expands or collapses a panel section.
fn heading_button(parent: &mut ChildSpawnerCommands, title: &str, action: Action) {
    parent
        .spawn((
            WidgetButton,
            action,
            TabIndex(0),
            Outline::new(px(1), px(1), Color::NONE),
            Node {
                min_height: px(28),
                align_items: AlignItems::Center,
                ..default()
            },
        ))
        .observe(activate)
        .with_children(|parent| {
            parent.spawn((
                text(format!("[-] {title}"), 13.0, ACCENT),
                SectionLabel(matches!(action, Action::GainSection)),
            ));
        });
}

/// Apply a section, focus, mute, or solo action and report failures.
fn activate(
    event: On<Activate>,
    actions: Query<&Action>,
    mut state: ResMut<PanelState>,
    player: NonSend<Player>,
) {
    let Ok(action) = actions.get(event.entity) else {
        return;
    };
    let result = match *action {
        Action::GainSection => {
            state.gain_closed = !state.gain_closed;
            Ok(())
        }
        Action::MuteSection => {
            state.mute_closed = !state.mute_closed;
            Ok(())
        }
        Action::Focus(index, channel) => player
            .controls
            .mute
            .borrow_mut()
            .toggle_focus(index, channel),
        Action::Mute(index) => player.controls.mute.borrow_mut().toggle(index, false),
        Action::Solo(index) => player.controls.mute.borrow_mut().toggle(index, true),
    };
    if let Err(error) = result {
        web_sys::console::error_1(&error.clone().into());
        *player.controls.error.borrow_mut() = Some(error);
    }
}

/// Validate a slider value and publish a new gain revision.
fn slider_change(
    event: On<ValueChange<f32>>,
    sliders: Query<&GainSlider>,
    player: NonSend<Player>,
    mut commands: Commands,
) {
    let Ok(GainSlider(target)) = sliders.get(event.source) else {
        return;
    };
    if !event.value.is_finite() || !(0.0..=target.maximum()).contains(&event.value) {
        let error = "Invalid gain value";
        web_sys::console::error_1(&error.into());
        *player.controls.error.borrow_mut() = Some(error.into());
        return;
    }
    let mut gains = player.controls.gains.borrow_mut();
    match target {
        GainTarget::Master => gains.values.master = event.value,
        GainTarget::Chip(chip, part) => {
            gains
                .values
                .chips
                .insert((chip.clone(), *part), event.value);
        }
    }
    gains.revision = gains.revision.wrapping_add(1);
    commands
        .entity(event.source)
        .insert(SliderValue(event.value));
}

/// Build a labeled gain slider with a percentage display.
fn gain_row(parent: &mut ChildSpawnerCommands, target: GainTarget, label: &str, value: f32) {
    let maximum = target.maximum();
    parent
        .spawn(Node {
            width: percent(100),
            min_height: px(28),
            column_gap: px(6),
            align_items: AlignItems::Center,
            ..default()
        })
        .with_children(|parent| {
            parent.spawn((
                text(label, 12.0, TEXT_COLOR),
                Node {
                    width: px(72),
                    ..default()
                },
            ));
            parent
                .spawn((
                    GainSlider(target.clone()),
                    Slider {
                        track_click: TrackClick::Snap,
                        ..default()
                    },
                    SliderValue(value),
                    SliderRange::new(0.0, maximum),
                    SliderStep(0.01),
                    TabIndex(0),
                    Outline::new(px(1), px(1), Color::NONE),
                    Node {
                        flex_grow: 1.0,
                        height: px(20),
                        justify_content: JustifyContent::Center,
                        flex_direction: FlexDirection::Column,
                        ..default()
                    },
                ))
                .observe(slider_change)
                .with_children(|parent| {
                    parent.spawn((
                        Node {
                            height: px(4),
                            border_radius: BorderRadius::all(px(2)),
                            ..default()
                        },
                        BackgroundColor(BUTTON_COLOR),
                    ));
                    parent
                        .spawn(Node {
                            position_type: PositionType::Absolute,
                            left: px(0),
                            right: px(12),
                            top: px(4),
                            bottom: px(4),
                            ..default()
                        })
                        .with_children(|parent| {
                            parent.spawn((
                                GainThumb,
                                SliderThumb,
                                Node {
                                    position_type: PositionType::Absolute,
                                    left: percent(value / maximum * 100.0),
                                    width: px(12),
                                    height: px(12),
                                    border_radius: BorderRadius::MAX,
                                    ..default()
                                },
                                BackgroundColor(ACCENT),
                            ));
                        });
                });
            parent.spawn((
                text(format!("{:.0}%", value * 100.0), 12.0, TEXT_COLOR),
                GainValue(target),
                Node {
                    width: px(36),
                    ..default()
                },
            ));
        });
}

/// Build a keyboard-accessible panel action button.
fn action_button(parent: &mut ChildSpawnerCommands, label: &str, action: Action, size: Vec2) {
    parent
        .spawn((
            WidgetButton,
            action,
            TabIndex(0),
            Outline::new(px(1), px(1), Color::NONE),
            Node {
                width: px(size.x),
                min_width: px(size.x),
                height: px(size.y),
                align_items: AlignItems::Center,
                justify_content: JustifyContent::Center,
                border_radius: BorderRadius::all(px(4)),
                ..default()
            },
            BackgroundColor(BUTTON_COLOR),
        ))
        .observe(activate)
        .with_children(|parent| {
            parent.spawn(text(label, 12.0, TEXT_COLOR));
        });
}

/// Build focus buttons for each voice and shared mute/solo group controls.
fn mute_row(parent: &mut ChildSpawnerCommands, index: usize, row: &mute::Row) {
    parent
        .spawn(Node {
            width: percent(100),
            min_height: px(28),
            column_gap: px(4),
            align_items: AlignItems::Center,
            ..default()
        })
        .with_children(|parent| {
            for channel in (0..64).filter(|channel| row.group & (1_u64 << channel) != 0) {
                action_button(parent, "", Action::Focus(index, channel), vec2(24.0, 20.0));
            }
            parent.spawn((
                text(mute::channel_label(row), 12.0, TEXT_COLOR),
                Node {
                    flex_grow: 1.0,
                    ..default()
                },
            ));
            action_button(parent, "M", Action::Mute(index), vec2(28.0, 24.0));
            action_button(parent, "S", Action::Solo(index), vec2(28.0, 24.0));
        });
}

/// Reconcile panel rows, values, and button states with the current player.
fn update(
    mut commands: Commands,
    player: NonSend<Player>,
    mut state: ResMut<PanelState>,
    mut bodies: ParamSet<(
        Query<(Entity, &mut Node), (With<GainBody>, Without<GainThumb>)>,
        Query<(Entity, &mut Node), (With<MuteBody>, Without<GainThumb>)>,
    )>,
    mut buttons: Query<(
        Entity,
        &Action,
        &mut BackgroundColor,
        Has<InteractionDisabled>,
    )>,
    sliders: Query<(Entity, &GainSlider, &SliderValue)>,
    children: Query<&Children>,
    mut thumbs: Query<&mut Node, (With<GainThumb>, Without<GainBody>, Without<MuteBody>)>,
    mut values: Query<(&GainValue, &mut Text), Without<SectionLabel>>,
    mut sections: Query<(&SectionLabel, &mut Text), Without<GainValue>>,
    mut text_colors: Query<&mut TextColor>,
    mut outlines: Query<(Entity, &mut Outline)>,
    mut input_focus: ResMut<InputFocus>,
    focus_visible: Res<InputFocusVisible>,
) {
    if player.controls.clear_panel_focus.replace(false) {
        input_focus.clear();
    }
    for (entity, mut outline) in &mut outlines {
        outline.color = if focus_visible.0 && input_focus.get() == Some(entity) {
            Color::WHITE
        } else {
            Color::NONE
        };
    }
    for (section, mut label) in &mut sections {
        let (closed, title) = if section.0 {
            (state.gain_closed, "CHIP GAIN")
        } else {
            (state.mute_closed, "SOLO / MUTE")
        };
        **label = format!("[{}] {title}", if closed { "+" } else { "-" });
    }
    let gains = player.controls.gains.borrow();
    if let Ok((entity, mut node)) = bodies.p0().single_mut() {
        node.display = if state.gain_closed {
            Display::None
        } else {
            Display::Flex
        };
        if state.gain_layout != Some(gains.layout_revision) {
            commands.entity(entity).despawn_related::<Children>();
            commands.entity(entity).with_children(|parent| {
                gain_row(parent, GainTarget::Master, "Master", gains.values.master);
                if gains.rows.is_empty() {
                    parent.spawn(text("No chip outputs", 12.0, TEXT_COLOR));
                }
                let mut last_chip = None;
                for (chip, part) in &gains.rows {
                    if last_chip.as_ref() != Some(chip) {
                        chip_heading(parent, format!("{chip:?}").to_uppercase(), true);
                        last_chip = Some(chip.clone());
                    }
                    let target = GainTarget::Chip(chip.clone(), *part);
                    let label = GainPart::controls(chip)
                        .iter()
                        .find(|(candidate, _)| candidate == part)
                        .map(|(_, label)| *label)
                        .expect("gain part belongs to chip");
                    let value = target.value(&gains.values);
                    gain_row(parent, target, label, value);
                }
            });
            state.gain_layout = Some(gains.layout_revision);
        }
    }
    for (entity, target, value) in &sliders {
        for child in children.iter_descendants(entity) {
            if let Ok(mut node) = thumbs.get_mut(child) {
                node.left = percent(value.0 / target.0.maximum() * 100.0);
            }
        }
    }
    for (key, mut text) in &mut values {
        let value = key.0.value(&gains.values);
        **text = format!("{:.0}%", value * 100.0);
    }
    drop(gains);

    let mute = player.controls.mute.borrow();
    let layout_changed = state.mute_layout.len() != mute.rows().len()
        || state.mute_layout.iter().zip(mute.rows()).any(|(old, row)| {
            old.0 != row.chip
                || old.1 != row.instance
                || old.2 != row.channel
                || old.3 != row.lane_base
                || old.4 != row.group
        });
    if let Ok((entity, mut node)) = bodies.p1().single_mut() {
        node.display = if state.mute_closed {
            Display::None
        } else {
            Display::Flex
        };
        if !state.mute_built || layout_changed {
            commands.entity(entity).despawn_related::<Children>();
            commands.entity(entity).with_children(|parent| {
                if mute.rows().is_empty() {
                    parent.spawn(text("No supported channels", 12.0, TEXT_COLOR));
                }
                let mut last_source = None;
                for (index, row) in mute.rows().iter().enumerate() {
                    let source = (row.chip.clone(), row.instance);
                    if last_source.as_ref() != Some(&source) {
                        chip_heading(
                            parent,
                            format!("{:?} #{}", row.chip, row.instance as u8 + 1).to_uppercase(),
                            last_source.is_some(),
                        );
                        last_source = Some(source);
                    }
                    mute_row(parent, index, row);
                }
            });
            state.mute_layout = mute
                .rows()
                .iter()
                .map(|row| {
                    (
                        row.chip.clone(),
                        row.instance,
                        row.channel,
                        row.lane_base,
                        row.group,
                    )
                })
                .collect();
            state.mute_built = true;
        }
    }
    for (entity, action, mut background, disabled) in &mut buttons {
        let (color, should_disable, active) = match *action {
            Action::Focus(index, channel) => {
                let Some(row) = mute.rows().get(index) else {
                    continue;
                };
                let lane = row.lane_base + u16::from(channel);
                let [r, g, b] = VOICE_COLORS[usize::from(lane) % VOICE_COLORS.len()];
                let alpha = if mute.focused().is_some_and(|selected| selected != lane) {
                    0.25
                } else {
                    1.0
                };
                (Color::srgba(r, g, b, alpha), false, false)
            }
            Action::Mute(index) | Action::Solo(index) => {
                let Some(row) = mute.rows().get(index) else {
                    continue;
                };
                let active = if matches!(action, Action::Mute(_)) {
                    row.muted
                } else {
                    row.soloed
                };
                (
                    if active { ACCENT } else { BUTTON_COLOR },
                    row.rhythm,
                    active,
                )
            }
            _ => continue,
        };
        background.0 = color;
        for child in children.iter_descendants(entity) {
            if let Ok(mut text_color) = text_colors.get_mut(child) {
                text_color.0 = if should_disable {
                    Color::srgb(0.32, 0.38, 0.4)
                } else if active {
                    Color::srgb(0.04, 0.09, 0.12)
                } else {
                    TEXT_COLOR
                };
            }
        }
        if should_disable != disabled {
            if should_disable {
                commands.entity(entity).insert(InteractionDisabled);
            } else {
                commands.entity(entity).remove::<InteractionDisabled>();
            }
        }
    }
}

/// Publish panel bounds and keyboard focus after UI layout has completed.
fn update_input_state(
    player: NonSend<Player>,
    panel: Query<(&ComputedNode, &UiGlobalTransform), With<Panel>>,
    focus: Res<InputFocus>,
    actions: Query<(), Or<(With<Action>, With<GainSlider>)>>,
) {
    if let Ok((node, transform)) = panel.single() {
        let scale = node.inverse_scale_factor();
        let center = transform.translation * scale;
        player
            .controls
            .panel_bounds
            .set(Some(Rect::from_center_size(center, node.size() * scale)));
    }
    player
        .controls
        .panel_has_focus
        .set(focus.get().is_some_and(|entity| actions.contains(entity)));
}
