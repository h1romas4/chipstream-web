//! World-space snowfall and a winter night sky around the piano roll.

use bevy::{
    asset::RenderAssetUsages,
    light::NotShadowCaster,
    mesh::{Indices, PrimitiveTopology, VertexAttributeValues},
    prelude::*,
};

use crate::camera::{RollCamera, fit_camera};

/// Number of reusable snowflakes in the scene.
const FLAKE_COUNT: u32 = 1_500;
const MIN_Y: f32 = -2.0;
const MAX_Y: f32 = 28.0;
const SKY_RADIUS: f32 = 200.0;
const STAR_COUNT: u32 = 1_000;
const STAR_SEGMENTS: u32 = 8;

/// Install the winter scene in the same 3D world as the piano roll.
pub struct SnowPlugin;

impl Plugin for SnowPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, (setup, setup_sky))
            .add_systems(Update, (animate, center_sky.after(fit_camera)));
    }
}

/// Marks the distant sky meshes that follow the camera's position.
#[derive(Component)]
struct Sky;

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

/// Create a softly colored sky sphere and a single mesh of distant stars.
fn setup_sky(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let mut sky = Sphere::new(SKY_RADIUS).mesh().uv(64, 32);
    let Some(VertexAttributeValues::Float32x3(positions)) = sky.attribute(Mesh::ATTRIBUTE_POSITION)
    else {
        panic!("sky sphere must contain 3D positions");
    };
    let colors: Vec<[f32; 4]> = positions
        .iter()
        .map(|&position| {
            let direction = Vec3::from_array(position).normalize();
            let band = (1.0
                - (direction.y * 0.75 + direction.x * 0.28 + direction.z * 0.12 + 0.35).abs()
                    * 2.2)
                .max(0.0)
                .powi(3);
            let variation = 0.65
                + 0.35
                    * (direction.x * 9.0 + direction.z * 6.0 + direction.y * 4.0)
                        .sin()
                        .powi(2);
            let color = Color::srgb(
                0.035 + band * variation * 0.10,
                0.045 + band * variation * 0.075,
                0.11 + band * variation * 0.20,
            )
            .to_linear();
            [color.red, color.green, color.blue, 1.0]
        })
        .collect();
    sky.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    let sky_material = materials.add(StandardMaterial {
        unlit: true,
        cull_mode: None,
        ..default()
    });
    commands.spawn((
        Mesh3d(meshes.add(sky)),
        MeshMaterial3d(sky_material),
        Sky,
        NotShadowCaster,
        Pickable::IGNORE,
    ));

    let vertex_count = (STAR_COUNT * STAR_SEGMENTS) as usize;
    let mut positions = Vec::with_capacity(vertex_count);
    let mut normals = Vec::with_capacity(vertex_count);
    let mut colors = Vec::with_capacity(vertex_count);
    let mut indices = Vec::with_capacity((STAR_COUNT * (STAR_SEGMENTS - 2) * 3) as usize);
    for index in 0..STAR_COUNT {
        let y = fraction(index, 10) * 2.0 - 1.0;
        let angle = fraction(index, 11) * std::f32::consts::TAU;
        let horizontal = (1.0 - y * y).sqrt();
        let direction = Vec3::new(horizontal * angle.cos(), y, horizontal * angle.sin());
        let right = direction.any_orthonormal_vector();
        let up = direction.cross(right);
        let center = direction * (SKY_RADIUS - 1.0);
        let size = 0.22 + fraction(index, 12).powi(3) * 0.26;
        let brightness = 0.19 + fraction(index, 13) * 0.18;
        let color = if fraction(index, 14) < 0.1 {
            Color::srgb(brightness, brightness * 0.10, brightness * 0.08)
        } else {
            Color::srgb(brightness * 0.08, brightness * 0.26, brightness)
        }
        .to_linear();
        for segment in 0..STAR_SEGMENTS {
            let angle = segment as f32 * std::f32::consts::TAU / STAR_SEGMENTS as f32;
            let offset = right * angle.cos() + up * angle.sin();
            positions.push((center + offset * size).to_array());
            normals.push((-direction).to_array());
            colors.push([color.red, color.green, color.blue, 1.0]);
        }
        let base = index * STAR_SEGMENTS;
        for segment in 1..STAR_SEGMENTS - 1 {
            indices.extend_from_slice(&[base, base + segment, base + segment + 1]);
        }
    }
    let stars = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals)
    .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, colors)
    .with_inserted_indices(Indices::U32(indices));
    let star_material = materials.add(StandardMaterial {
        unlit: true,
        cull_mode: None,
        ..default()
    });
    commands.spawn((
        Mesh3d(meshes.add(stars)),
        MeshMaterial3d(star_material),
        Sky,
        NotShadowCaster,
        Pickable::IGNORE,
    ));
}

/// Keep the distant sky centered on the moving camera without rotating it.
fn center_sky(
    cameras: Query<&Transform, (With<RollCamera>, Without<Sky>)>,
    mut sky: Query<&mut Transform, (With<Sky>, Without<RollCamera>)>,
) {
    let Ok(camera) = cameras.single() else {
        return;
    };
    for mut transform in &mut sky {
        transform.translation = camera.translation;
    }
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
