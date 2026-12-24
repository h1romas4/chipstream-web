import bevy_pbr::render::{
    forward_io::VertexOutput,
    mesh_view_bindings::globals,
};

fn hash(point: vec3<f32>) -> f32 {
    var p = fract(point * vec3<f32>(0.1031, 0.1030, 0.0973));
    p += dot(p, p.yzx + 33.33);
    return fract((p.x + p.y) * p.z);
}

fn noise(point: vec3<f32>) -> f32 {
    let cell = floor(point);
    let f = fract(point);
    let blend = f * f * (3.0 - 2.0 * f);
    let low = mix(
        mix(hash(cell), hash(cell + vec3<f32>(1.0, 0.0, 0.0)), blend.x),
        mix(hash(cell + vec3<f32>(0.0, 1.0, 0.0)), hash(cell + vec3<f32>(1.0, 1.0, 0.0)), blend.x),
        blend.y,
    );
    let high = mix(
        mix(hash(cell + vec3<f32>(0.0, 0.0, 1.0)), hash(cell + vec3<f32>(1.0, 0.0, 1.0)), blend.x),
        mix(hash(cell + vec3<f32>(0.0, 1.0, 1.0)), hash(cell + vec3<f32>(1.0, 1.0, 1.0)), blend.x),
        blend.y,
    );
    return mix(low, high, blend.z);
}

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    let direction = normalize(in.world_normal);
    let phase = globals.time * (6.28318530718 / 3600.0);
    let drift = vec3<f32>(sin(phase), 0.0, 1.0 - cos(phase)) * 12.0;
    let position = direction * vec3<f32>(3.5, 8.0, 3.5) + drift;
    let clouds = noise(position) * 0.50
        + noise(position * 2.07 + 8.3) * 0.35
        + noise(position * 4.11 + 19.7) * 0.15;
    let density = smoothstep(0.55, 0.75, clouds);
    let dark_blue = vec3<f32>(0.00075, 0.00225, 0.00825);
    let cloud_blue = vec3<f32>(0.00675, 0.0175, 0.04125);
    return vec4<f32>(mix(dark_blue, cloud_blue, density), 1.0);
}
