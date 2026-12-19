//! World-space snowfall around the piano roll.

use bevy::{light::NotShadowCaster, prelude::*};

/// Number of reusable snowflakes in the scene.
const FLAKE_COUNT: u32 = 1_500;
const MIN_Y: f32 = -2.0;
const MAX_Y: f32 = 28.0;

/// Install snowfall in the same 3D scene as the piano roll.
pub struct SnowPlugin;

impl Plugin for SnowPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, setup).add_systems(Update, animate);
    }
}

/// World-space anchor and motion of a snowflake.
#[derive(Component)]
struct Snowflake {
    anchor: Vec2,
    speed: f32,
    phase: f32,
}

/// Distribute snowflakes deterministically without adding a random dependency.
fn fraction(index: u32, salt: u32) -> f32 {
    let mut value = index
        .wrapping_mul(0x9e37_79b9)
        .wrapping_add(salt.wrapping_mul(0x85eb_ca6b));
    value = (value ^ (value >> 16)).wrapping_mul(0x7feb_352d);
    value = (value ^ (value >> 15)).wrapping_mul(0x846c_a68b);
    (value ^ (value >> 16)) as f32 / u32::MAX as f32
}

/// Place shared, unlit sphere meshes throughout the volume around the keyboard.
fn setup(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let mesh = meshes.add(Sphere::new(1.0).mesh().uv(8, 6));
    let material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.78, 0.88, 0.94),
        unlit: true,
        ..default()
    });

    for index in 0..FLAKE_COUNT {
        let x = (fraction(index, 1) - 0.5) * 50.0;
        let y = MIN_Y + fraction(index, 2) * (MAX_Y - MIN_Y);
        let z = -5.0 + (fraction(index, 3) - 0.5) * 50.0;
        let radius = 0.035 + fraction(index, 4) * 0.055;
        commands.spawn((
            Mesh3d(mesh.clone()),
            MeshMaterial3d(material.clone()),
            Transform::from_xyz(x, y, z).with_scale(Vec3::splat(radius)),
            Snowflake {
                anchor: Vec2::new(x, z),
                speed: 0.7 + fraction(index, 5) * 1.0,
                phase: fraction(index, 6) * std::f32::consts::TAU,
            },
            NotShadowCaster,
            Pickable::IGNORE,
        ));
    }
}

/// Let snow fall and drift in world space, independently of song playback.
fn animate(time: Res<Time>, mut flakes: Query<(&mut Snowflake, &mut Transform)>) {
    let delta = time.delta_secs();
    for (mut flake, mut transform) in &mut flakes {
        transform.translation.y = MIN_Y
            + (transform.translation.y - MIN_Y - flake.speed * delta).rem_euclid(MAX_Y - MIN_Y);
        flake.phase = (flake.phase + delta * 0.7).rem_euclid(std::f32::consts::TAU);
        transform.translation.x = flake.anchor.x + flake.phase.sin() * 0.5;
        transform.translation.z = flake.anchor.y + flake.phase.cos() * 0.3;
    }
}
