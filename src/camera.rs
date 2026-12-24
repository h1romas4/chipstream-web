//! Camera framing, animated shots, and collision-aware piano-roll flythroughs.

use std::sync::atomic::Ordering;

use bevy::{prelude::*, window::PrimaryWindow};
use chipstream_bevy::PlaybackClock;
use chipstream_web::piano_roll::{Note, focused_pitch_range, future_offsets};

use crate::{
    FIRST_PITCH, KEYBOARD_WIDTH, LAST_PITCH, PLAYLIST_GAP_FRAMES, Player, SongState, TRAIL_DEPTH,
    note_transform, pitch_x,
};

const CAMERA_SHOT_SECONDS: f64 = 8.0;
const CAMERA_RETURN_SECONDS: f32 = 3.0;
const CAMERA_FOCUS_SECONDS: f32 = 1.5;
const FLYTHROUGH_SECONDS: f32 = 6.0;
const FLYTHROUGH_STEP_SECONDS: f32 = 0.1;
const FLYTHROUGH_CLEARANCE: f32 = 0.35;

/// Marks the camera that follows piano-roll playback.
#[derive(Component)]
pub(super) struct RollCamera;

/// Camera shot state, driven by decoder frames rather than render updates.
///
/// Shot time stops while playback is paused. Transitions into or out of a
/// focused practice view may continue independently of the song timeline.
#[derive(Resource)]
pub(super) struct CameraMotion {
    /// Whether automatic camera shots are enabled.
    enabled: bool,
    /// Running playback frames accumulated across wrapping counter updates.
    elapsed_frames: u64,
    /// Last decoder frame observed while playback was running.
    last_frame: Option<u32>,
    /// Smoothed horizontal position of the notes being followed.
    focus_x: f32,
    /// Whether a newly loaded song requests a camera transition.
    reset_requested: bool,
    /// Seed used to choose the sequence of shots.
    seed: u32,
    /// Whether the preceding update observed finished playback.
    was_finished: bool,
    /// Practice lane and pitch range used to frame the focused view.
    practice_lane: Option<u16>,
    practice_range: Option<(f32, f32)>,
    /// In-progress transition between camera views.
    transition: Option<CameraTransition>,
    /// Planned flythrough and the shots used to avoid repeated attempts.
    flythrough: Option<Flythrough>,
    flythrough_attempt: Option<u64>,
    last_flythrough: Option<u64>,
}

/// Collision-checked path through the piano-roll note geometry.
struct Flythrough {
    /// Shot on which this path begins.
    shot: u64,
    /// Horizontal center, offset, and travel direction of the path.
    center_x: f32,
    offset_x: f32,
    direction: f32,
    /// Start and end depths in world coordinates.
    start_z: f32,
    end_z: f32,
}

/// Interpolate from a captured view to a changing target view.
struct CameraTransition {
    /// View captured at the start of the transition.
    from: Transform,
    /// Elapsed transition time in seconds.
    elapsed: f32,
    /// Whether this transition should progress during paused playback.
    animate_when_paused: bool,
}

impl CameraTransition {
    /// Advance the transition and blend position, rotation, and scale.
    fn step(&mut self, to: Transform, delta: f32) -> Transform {
        self.elapsed = (self.elapsed + delta).min(CAMERA_RETURN_SECONDS);
        if self.elapsed == 0.0 {
            return self.from;
        }
        let progress = self.elapsed / CAMERA_RETURN_SECONDS;
        let blend = progress * progress * (3.0 - 2.0 * progress);
        Transform {
            translation: self.from.translation.lerp(to.translation, blend),
            rotation: self.from.rotation.slerp(to.rotation, blend),
            scale: self.from.scale.lerp(to.scale, blend),
        }
    }
}

impl Default for CameraMotion {
    fn default() -> Self {
        Self {
            enabled: true,
            elapsed_frames: 0,
            last_frame: None,
            focus_x: 0.0,
            reset_requested: false,
            seed: 0,
            was_finished: false,
            practice_lane: None,
            practice_range: None,
            transition: None,
            flythrough: None,
            flythrough_attempt: None,
            last_flythrough: None,
        }
    }
}

impl CameraMotion {
    /// Reset the movement timeline when a new drop is loaded.
    pub(super) fn reset_for_load(&mut self) {
        self.reset_timeline();
        self.reset_requested = true;
    }

    /// Reset the movement timeline and select a new shot sequence.
    pub(super) fn reset_for_start(&mut self, seed: u32) {
        self.reset_timeline();
        self.seed = seed;
    }

    /// Clear frame and flythrough history without changing the shot seed.
    fn reset_timeline(&mut self) {
        self.elapsed_frames = 0;
        self.last_frame = None;
        self.focus_x = 0.0;
        self.flythrough = None;
        self.flythrough_attempt = None;
        self.last_flythrough = None;
    }

    /// Accumulate wrapping output frames only while playback is running.
    fn advance(&mut self, running: bool, frame: u32) -> u32 {
        if running {
            let elapsed = self.last_frame.map_or(0, |last| frame.wrapping_sub(last));
            self.elapsed_frames += u64::from(elapsed);
            self.last_frame = Some(frame);
            elapsed
        } else {
            self.last_frame = None;
            0
        }
    }

    /// Smoothly follow the horizontal center of nearby notes.
    fn track_notes(&mut self, notes: &[Note], now: u32, origin: u32, rate: u32, frames: u32) {
        if let Some(target) = note_focus(notes, now, origin, rate) {
            let seconds = frames as f32 / rate as f32;
            let blend = 1.0 - (-seconds / CAMERA_FOCUS_SECONDS).exp();
            self.focus_x += (target - self.focus_x) * blend;
        }
    }
}

/// Update the camera for playback, practice focus, and paused transitions.
pub(super) fn fit_camera(
    windows: Query<&Window, With<PrimaryWindow>>,
    mut cameras: Query<&mut Transform, With<RollCamera>>,
    player: NonSend<Player>,
    clock: Res<PlaybackClock>,
    time: Res<Time>,
    mut motion: ResMut<CameraMotion>,
) {
    let frames = motion.advance(
        player.state == SongState::Playing && player.controls.running.get(),
        clock.output_frames(),
    );
    if frames > 0
        && motion.enabled
        && motion.flythrough.is_none()
        && player.origin_ready.load(Ordering::Acquire)
    {
        motion.track_notes(
            &player.notes,
            clock.output_frames(),
            player.origin.load(Ordering::Relaxed),
            clock.sample_rate(),
            frames,
        );
    }
    let (Ok(window), Ok(mut camera)) = (windows.single(), cameras.single_mut()) else {
        return;
    };
    if window.width() <= 0.0 || window.height() <= 0.0 {
        return;
    }
    let aspect = window.width() / window.height();
    let finished = player.state == SongState::Finished;
    let practice_lane = player.controls.mute.borrow().focused();
    let practice_changed = practice_lane != motion.practice_lane;
    let finished_changed = finished != motion.was_finished;
    motion.practice_lane = practice_lane;
    motion.was_finished = finished;
    if practice_changed {
        motion.practice_range = None;
    }
    let mut acquired_range = false;
    if let Some(lane) = practice_lane {
        let (now, origin) = if player.origin_ready.load(Ordering::Acquire) {
            (clock.output_frames(), player.origin.load(Ordering::Relaxed))
        } else {
            (0, 0)
        };
        if let Some((low, high)) = focused_pitch_range(
            &player.notes,
            lane,
            now,
            origin,
            clock.sample_rate() * 4,
            FIRST_PITCH..=LAST_PITCH,
        ) {
            let target = (pitch_x(low), pitch_x(high));
            if let Some(range) = &mut motion.practice_range {
                let seconds = frames as f32 / clock.sample_rate() as f32;
                let blend = 1.0 - (-seconds / CAMERA_FOCUS_SECONDS).exp();
                range.0 += (target.0 - range.0) * blend;
                range.1 += (target.1 - range.1) * blend;
            } else {
                motion.practice_range = Some(target);
                acquired_range = !practice_changed;
            }
        }
    }
    if practice_changed || acquired_range || finished_changed || motion.reset_requested {
        motion.transition =
            (motion.enabled || practice_changed || acquired_range).then_some(CameraTransition {
                from: *camera,
                elapsed: 0.0,
                animate_when_paused: practice_changed || acquired_range || motion.reset_requested,
            });
        motion.reset_requested = false;
    }
    let elapsed = motion.elapsed_frames as f64 / f64::from(clock.sample_rate());
    let shot = (elapsed / CAMERA_SHOT_SECONDS).floor() as u64;
    let shot_time = (elapsed % CAMERA_SHOT_SECONDS) as f32;
    let flying_enabled = motion.enabled
        && practice_lane.is_none()
        && player.state == SongState::Playing
        && player.origin_ready.load(Ordering::Acquire);
    if !flying_enabled
        || motion
            .flythrough
            .as_ref()
            .is_some_and(|fly| fly.shot != shot)
    {
        motion.flythrough = None;
    }
    if flying_enabled
        && player.controls.running.get()
        && shot >= 2
        && shot_time < 0.5
        && motion.flythrough_attempt != Some(shot)
        && motion.last_flythrough.is_none_or(|last| shot >= last + 4)
        && motion.transition.is_none()
    {
        motion.flythrough_attempt = Some(shot);
        let origin = player.origin.load(Ordering::Relaxed);
        let next = player
            .end_frame
            .zip(player.next.as_ref())
            .filter(|_| player.next_error.is_none())
            .map(|(end, next)| {
                (
                    next.notes.as_slice(),
                    origin.wrapping_add(end).wrapping_add(PLAYLIST_GAP_FRAMES),
                )
            });
        motion.flythrough = plan_flythrough(
            shot,
            aspect,
            elapsed,
            shot_time,
            motion.seed,
            motion.focus_x,
            clock.output_frames(),
            origin,
            clock.sample_rate(),
            &player.notes,
            next,
        );
        if motion.flythrough.is_some() {
            motion.last_flythrough = Some(shot);
        }
    }
    let mut target = if practice_lane.is_some() {
        practice_camera_transform(aspect, motion.practice_range)
    } else if finished {
        camera_transform(aspect)
    } else {
        camera_view(aspect, motion.enabled, elapsed, motion.seed, motion.focus_x)
    };
    if let Some(fly) = &motion.flythrough {
        target = flythrough_view(target, fly, shot_time);
    }
    let practice_transition = motion
        .transition
        .as_ref()
        .is_some_and(|transition| transition.animate_when_paused);
    let desired = if !motion.enabled && !practice_transition {
        motion.transition = None;
        target
    } else if let Some(transition) = &mut motion.transition {
        let delta = if transition.animate_when_paused || finished || player.controls.running.get() {
            time.delta_secs()
        } else {
            0.0
        };
        let desired = transition.step(target, delta);
        if transition.elapsed >= CAMERA_RETURN_SECONDS {
            motion.transition = None;
        }
        desired
    } else {
        target
    };
    if *camera != desired {
        *camera = desired;
    }
}

/// Interpolate a camera view along a planned flythrough.
fn flythrough_view(base: Transform, fly: &Flythrough, time: f32) -> Transform {
    let progress = (time / FLYTHROUGH_SECONDS).clamp(0.0, 1.0);
    let envelope = (progress / 0.25)
        .min((1.0 - progress) / 0.25)
        .clamp(0.0, 1.0);
    let blend = envelope * envelope * (3.0 - 2.0 * envelope);
    let phase = progress * std::f32::consts::TAU;
    let position = Vec3::new(
        fly.center_x + fly.offset_x + fly.direction * 0.55 * phase.sin(),
        1.45 + 0.25 * phase.sin(),
        fly.start_z + (fly.end_z - fly.start_z) * progress,
    );
    let fly_view = Transform::from_translation(position)
        .looking_at(position + Vec3::new(0.0, -0.15, 1.0), Vec3::Y);
    Transform {
        translation: base.translation.lerp(fly_view.translation, blend),
        rotation: base.rotation.slerp(fly_view.rotation, blend),
        scale: base.scale,
    }
}

/// Find a depth interval that remains forward-moving while blending shots.
fn flythrough_depth(
    aspect: f32,
    elapsed: f64,
    shot_time: f32,
    seed: u32,
    focus_x: f32,
) -> Option<(f32, f32)> {
    let remaining = FLYTHROUGH_SECONDS - shot_time;
    let steps = (remaining / FLYTHROUGH_STEP_SECONDS).ceil() as u32;
    let samples: Vec<_> = (0..=steps)
        .map(|step| {
            let delta = (step as f32 * FLYTHROUGH_STEP_SECONDS).min(remaining);
            let time = shot_time + delta;
            let progress = time / FLYTHROUGH_SECONDS;
            let envelope = (progress / 0.25)
                .min((1.0 - progress) / 0.25)
                .clamp(0.0, 1.0);
            let blend = envelope * envelope * (3.0 - 2.0 * envelope);
            let base_z = camera_view(aspect, true, elapsed + f64::from(delta), seed, focus_x)
                .translation
                .z;
            (progress, blend, base_z)
        })
        .collect();
    let first = samples.first()?.2;
    let last = samples.last()?.2;
    if first >= -0.5 || last <= first + 0.25 {
        return None;
    }
    for step in 1..=20 {
        let end = -(step as f32) * 0.5;
        let start = end - 4.3;
        if start < -TRAIL_DEPTH {
            continue;
        }
        let mut previous = f32::NEG_INFINITY;
        let forward = samples.iter().all(|&(progress, blend, base)| {
            let z = base + (start + (end - start) * progress - base) * blend;
            let forward = z >= previous - 0.005;
            previous = z;
            forward
        });
        if forward {
            return Some((start, end));
        }
    }
    None
}

/// Find a forward path near notes without intersecting their bounding boxes.
fn plan_flythrough(
    shot: u64,
    aspect: f32,
    elapsed: f64,
    shot_time: f32,
    seed: u32,
    focus_x: f32,
    now: u32,
    origin: u32,
    rate: u32,
    notes: &[Note],
    next: Option<(&[Note], u32)>,
) -> Option<Flythrough> {
    let (start_z, end_z) = flythrough_depth(aspect, elapsed, shot_time, seed, focus_x)?;
    let mut candidates: Vec<_> = (-6..=6)
        .map(|offset| {
            (
                Flythrough {
                    shot,
                    center_x: focus_x,
                    offset_x: offset as f32 * 0.5,
                    direction: if seed & 1 == 0 { 1.0 } else { -1.0 },
                    start_z,
                    end_z,
                },
                0_u32,
                0_u32,
            )
        })
        .collect();
    let next_notes = next
        .into_iter()
        .flat_map(|(notes, origin)| notes.iter().map(move |note| (note, origin)));
    let all_notes: Vec<_> = notes
        .iter()
        .map(|note| (note, origin))
        .chain(next_notes)
        .filter(|(note, _)| (FIRST_PITCH..=LAST_PITCH).contains(&note.pitch))
        .collect();
    for step in 0..=((FLYTHROUGH_SECONDS - shot_time) / FLYTHROUGH_STEP_SECONDS).ceil() as u32 {
        let delta = (step as f32 * FLYTHROUGH_STEP_SECONDS).min(FLYTHROUGH_SECONDS - shot_time);
        let time = shot_time + delta;
        let predicted_now = now.wrapping_add((delta * rate as f32) as u32);
        let base = camera_view(aspect, true, elapsed + f64::from(delta), seed, focus_x);
        let positions: Vec<_> = candidates
            .iter()
            .map(|(fly, _, _)| flythrough_view(base, fly, time).translation)
            .collect();
        for &(note, note_origin) in &all_notes {
            let Some(transform) = note_transform(note, predicted_now, note_origin, rate) else {
                continue;
            };
            let half = transform.scale * 0.5;
            for ((_, collisions, nearby), position) in candidates.iter_mut().zip(&positions) {
                let separation = (*position - transform.translation).abs() - half;
                if separation.max_element() < FLYTHROUGH_CLEARANCE {
                    *collisions += 1;
                }
                if separation.max_element() < 2.0 {
                    *nearby += 1;
                }
            }
        }
    }
    candidates
        .into_iter()
        .filter(|(_, collisions, nearby)| *collisions == 0 && *nearby > 0)
        .max_by_key(|(_, _, nearby)| *nearby)
        .map(|(fly, _, _)| fly)
}

/// Frame the focused practice lane around its current pitch range.
fn practice_camera_transform(aspect: f32, range: Option<(f32, f32)>) -> Transform {
    let (low, high) = range.unwrap_or((-KEYBOARD_WIDTH * 0.5, KEYBOARD_WIDTH * 0.5));
    let zoom = ((high - low + 4.0) / KEYBOARD_WIDTH).clamp(0.4, 1.0);
    let scale = 1.25 * zoom * ((4.0 / 3.0) / aspect).max(1.0);
    let target = Vec3::new((low + high) * 0.5, 0.0, -3.5 * scale);
    Transform::from_translation(target + Vec3::new(3.0, 14.0, 19.0) * scale)
        .looking_at(target, Vec3::Y)
}

/// One deterministic camera shot and its interpolation parameters.
struct CameraShot {
    target: Vec3,
    angle: f32,
    distance: f32,
    height: f32,
}

/// Find the horizontal center of notes near the playhead.
fn note_focus(notes: &[Note], now: u32, origin: u32, rate: u32) -> Option<f32> {
    let mut weights = [0.0_f32; (LAST_PITCH - FIRST_PITCH + 1) as usize];
    for note in notes {
        if !(FIRST_PITCH..=LAST_PITCH).contains(&note.pitch) {
            continue;
        }
        if let Some((start, end)) = future_offsets(note, now, origin, rate * 4)
            && end > start
        {
            weights[usize::from(note.pitch - FIRST_PITCH)] +=
                1.0 / (1.0 + start as f32 / rate as f32);
        }
    }
    let mut best = None;
    for center in 0..weights.len() {
        let lower = center.saturating_sub(6);
        let upper = (center + 7).min(weights.len());
        let (weight, x) = weights[lower..upper].iter().enumerate().fold(
            (0.0, 0.0),
            |(total, x), (index, &weight)| {
                (
                    total + weight,
                    x + weight * pitch_x(FIRST_PITCH + (lower + index) as u8),
                )
            },
        );
        if weight > 0.0 && best.is_none_or(|(best_weight, _)| weight > best_weight) {
            best = Some((weight, x / weight));
        }
    }
    best.map(|(_, x)| x)
}

/// Select a seeded shot for an elapsed shot index.
fn camera_shot(index: u32, aspect: f32, seed: u32, focus_x: f32) -> CameraShot {
    let portrait = ((0.95 - aspect) / 0.49).clamp(0.0, 1.0);
    if index == 0 {
        return CameraShot {
            target: Vec3::new(-3.5 * portrait, 0.0, -5.0),
            angle: 10.0_f32.atan2(21.0),
            distance: Vec2::new(10.0, 21.0).length(),
            height: 15.0,
        };
    }

    let variation = |salt: u32| {
        let mut value = index
            .wrapping_mul(0x9e37_79b9)
            .wrapping_add(seed)
            .wrapping_add(salt);
        value = (value ^ (value >> 16)).wrapping_mul(0x7feb_352d);
        value = (value ^ (value >> 15)).wrapping_mul(0x846c_a68b);
        (value ^ (value >> 16)) as f32 / u32::MAX as f32
    };
    let close = index % 2 == 1;
    let keyboard = index % 4 == 1;
    let target = if close {
        Vec3::new(
            focus_x + (variation(1) - 0.5) * 0.8,
            if keyboard { 0.25 } else { 1.5 },
            if keyboard { 0.0 } else { -4.0 },
        )
    } else {
        Vec3::new(
            focus_x * 0.5 + (variation(1) - 0.5) * 2.0 - 2.0 * portrait,
            0.5,
            -5.0,
        )
    };
    let phase = f32::from((seed ^ (seed >> 16)) as u16) / 65_536.0 * std::f32::consts::TAU;
    let orbit = ((index as f32 * 0.68 + phase).sin() - phase.sin()) * 2.2;
    CameraShot {
        target,
        angle: (10.0_f32.atan2(21.0) + orbit + (variation(2) - 0.5) * 0.8)
            .rem_euclid(std::f32::consts::TAU),
        distance: if close {
            5.0 + variation(3) * 2.5
        } else {
            19.0 + variation(3) * 5.0
        },
        height: if close {
            3.0 + variation(4) * 2.0
        } else {
            12.0 + variation(4) * 5.0
        },
    }
}

/// Interpolate between automatic shots or return the static view.
fn camera_view(aspect: f32, enabled: bool, elapsed: f64, seed: u32, focus_x: f32) -> Transform {
    let base = camera_transform(aspect);
    if !enabled {
        return base;
    }
    let shot = elapsed / CAMERA_SHOT_SECONDS;
    let index = shot.floor() as u32;
    let start = camera_shot(index, aspect, seed, focus_x);
    let end = camera_shot(index.wrapping_add(1), aspect, seed, focus_x);
    let phase = ((shot.fract() as f32 - 0.1) / 0.8).clamp(0.0, 1.0);
    let blend = phase * phase * (3.0 - 2.0 * phase);
    let angle_delta = (end.angle - start.angle + std::f32::consts::PI)
        .rem_euclid(std::f32::consts::TAU)
        - std::f32::consts::PI;
    let angle = start.angle + angle_delta * blend;
    let distance = start.distance + (end.distance - start.distance) * blend;
    let height = start.height + (end.height - start.height) * blend;
    let target = start.target.lerp(end.target, blend);
    let portrait = ((0.95 - aspect) / 0.49).clamp(0.0, 1.0);
    let base_target = Vec3::new(-3.5 * portrait, 0.0, -5.0);
    let scale = (base.translation - base_target).length() / Vec3::new(10.0, 15.0, 21.0).length();
    let position =
        target + Vec3::new(angle.sin() * distance, height, angle.cos() * distance) * scale;
    let mut desired = Transform::from_translation(position).looking_at(target, Vec3::Y);
    desired.rotate_local_z(portrait * 0.9);
    desired
}

/// Compute the static overview for the window's aspect ratio.
fn camera_transform(aspect: f32) -> Transform {
    let portrait = ((0.95 - aspect) / 0.49).clamp(0.0, 1.0);
    let wide = ((aspect - 4.0 / 3.0) / (16.0 / 9.0 - 4.0 / 3.0)).clamp(0.0, 1.0);
    let landscape_scale = (1.0 - 0.08 * wide) * ((4.0 / 3.0) / aspect).max(1.0);
    let portrait_scale = (0.83 / aspect).max(1.0);
    let scale = landscape_scale * (1.0 - portrait) + portrait_scale * portrait;
    let target = Vec3::new(-3.5 * portrait, 0.0, -5.0);
    let position = target + Vec3::new(10.0, 15.0, 21.0) * scale;
    let mut desired = Transform::from_translation(position).looking_at(target, Vec3::Y);
    desired.rotate_local_z(portrait * 0.9);
    desired
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_focus_follows_the_densest_nearby_notes() {
        let rate = 48_000;
        let origin = u32::MAX - 10;
        let note = |id, pitch, start, end| Note {
            id,
            pitch,
            previous_pitch: None,
            channel: 0,
            lane: 0,
            lanes: 8,
            start,
            end: Some(end),
        };
        let notes = [
            note(0, 40, 0, rate * 2),
            note(1, 84, 0, rate * 2),
            note(2, 87, 0, rate * 2),
            note(3, 5, 0, rate * 2),
            note(4, 105, rate * 5, rate * 6),
            note(5, 100, 0, 1),
        ];
        let now = origin.wrapping_add(rate);
        let focus = note_focus(&notes, now, origin, rate).unwrap();
        assert!((focus - (pitch_x(84) + pitch_x(87)) * 0.5).abs() < 0.001);
        assert!(note_focus(&notes[3..], now, origin, rate).is_none());
        assert!(note_focus(&notes, origin.wrapping_sub(rate * 6), origin, rate).is_none());
        let mut motion = CameraMotion::default();
        motion.track_notes(&notes, now, origin, rate, rate);
        assert!(motion.focus_x > 0.0 && motion.focus_x < focus);
        let paused = motion.focus_x;
        motion.track_notes(&notes, now, origin, rate, 0);
        assert_eq!(motion.focus_x, paused);
        motion.track_notes(&[], now, origin, rate, rate);
        assert_eq!(motion.focus_x, paused);
        let centered = camera_shot(1, 1.0, 0, focus);
        assert!((centered.target.x - focus).abs() <= 0.4);
    }

    #[test]
    fn camera_return_is_smooth_pausable_and_reaches_the_fixed_view() {
        let from = camera_view(1.0, true, 9.0, 0, 0.0);
        let target = camera_transform(1.0);
        let mut transition = CameraTransition {
            from,
            elapsed: 0.0,
            animate_when_paused: false,
        };
        assert_eq!(transition.step(target, 0.0), from);
        let halfway = transition.step(target, CAMERA_RETURN_SECONDS * 0.5);
        assert!(
            (halfway.translation - from.translation.lerp(target.translation, 0.5)).length()
                < 0.0001
        );
        assert_eq!(transition.step(target, 0.0), halfway);
        let mut restarted = CameraTransition {
            from: halfway,
            elapsed: 0.0,
            animate_when_paused: false,
        };
        assert_eq!(restarted.step(target, 0.0), halfway);
        let end = transition.step(target, CAMERA_RETURN_SECONDS);
        assert!((end.translation - target.translation).length() < 0.0001);
        assert!(end.rotation.dot(target.rotation).abs() > 0.99999);
        assert_eq!(transition.elapsed, CAMERA_RETURN_SECONDS);
    }

    #[test]
    fn camera_shots_are_varied_smooth_and_can_be_disabled() {
        for aspect in [0.4, 390.0 / 844.0, 0.8, 1.0, 16.0 / 9.0] {
            let fixed = camera_transform(aspect);
            assert_eq!(camera_view(aspect, false, 17.0, 0, 8.0), fixed);
            let start = camera_view(aspect, true, 0.0, 0, 0.0);
            assert!((fixed.translation - start.translation).length() < 0.0001);
            let keys = camera_shot(1, aspect, 0, 0.0);
            let notes = camera_shot(3, aspect, 0, 0.0);
            let wide = camera_shot(2, aspect, 0, 0.0);
            assert!(keys.distance < 8.0 && notes.distance < 8.0);
            assert!(wide.distance > 18.0);
            assert_eq!(keys.target.z, 0.0);
            assert_eq!(notes.target.z, -4.0);
            assert_ne!(keys.distance, camera_shot(5, aspect, 0, 0.0).distance);
            assert_ne!(keys.distance, camera_shot(1, aspect, 1, 0.0).distance);
            for seed in [0, 1, 100, u32::MAX] {
                for step in 0..1600 {
                    let t = f64::from(step) * 0.1;
                    let current = camera_view(aspect, true, t, seed, 0.0);
                    let next = camera_view(aspect, true, t + 0.1, seed, 0.0);
                    assert!(current.translation.is_finite() && current.rotation.is_finite());
                    assert!(current.translation.y > 1.0);
                    assert!((current.translation - next.translation).length() < 3.0);
                    assert!(current.rotation.dot(next.rotation).abs() > 0.995);
                }
            }
        }
    }

    #[test]
    fn camera_orbits_in_both_directions_during_playback() {
        for seed in [0, 1, 100, u32::MAX] {
            let mut left = false;
            let mut right = false;
            for index in 0..32 {
                let start = camera_shot(index, 16.0 / 9.0, seed, 0.0);
                let end = camera_shot(index + 1, 16.0 / 9.0, seed, 0.0);
                let delta = (end.angle - start.angle + std::f32::consts::PI)
                    .rem_euclid(std::f32::consts::TAU)
                    - std::f32::consts::PI;
                left |= delta < -0.1;
                right |= delta > 0.1;
            }
            assert!(left && right, "seed={seed}");
        }
    }

    #[test]
    fn flythrough_moves_toward_the_keyboard_and_skips_other_directions() {
        assert!(flythrough_depth(1.5, 0.0, 0.0, 0, 0.0).is_none());
        let (start_z, end_z) =
            flythrough_depth(1.5, 16.0, 0.0, 3, 0.0).expect("a forward route is available");
        let fly = Flythrough {
            shot: 2,
            center_x: 0.0,
            offset_x: 0.0,
            direction: -1.0,
            start_z,
            end_z,
        };
        let mut previous_z = f32::NEG_INFINITY;
        for step in 0..=60 {
            let time = step as f32 * FLYTHROUGH_STEP_SECONDS;
            let base = camera_view(1.5, true, 16.0 + f64::from(time), 3, 0.0);
            let view = flythrough_view(base, &fly, time);
            assert!(view.translation.z >= previous_z - 0.005);
            previous_z = view.translation.z;
            if (1.5..=4.5).contains(&time) {
                assert!((view.rotation * Vec3::NEG_Z).z > 0.0);
            }
        }
    }

    #[test]
    fn flythrough_avoids_notes_and_skips_empty_or_blocked_paths() {
        let rate = 48_000;
        let focus = pitch_x(60);
        let note = Note {
            id: 0,
            pitch: 60,
            previous_pitch: None,
            channel: 0,
            lane: 2,
            lanes: 8,
            start: 0,
            end: Some(rate * 12),
        };
        assert!(plan_flythrough(2, 1.5, 16.0, 0.0, 3, focus, 0, 0, rate, &[], None).is_none());
        let fly = plan_flythrough(
            2,
            1.5,
            16.0,
            0.0,
            3,
            focus,
            0,
            0,
            rate,
            std::slice::from_ref(&note),
            None,
        )
        .expect("a nearby clear route should be available");
        for step in 0..=60 {
            let time = step as f32 * FLYTHROUGH_STEP_SECONDS;
            let base = camera_view(1.5, true, 16.0 + f64::from(time), 3, focus);
            let position = flythrough_view(base, &fly, time).translation;
            if let Some(bounds) = note_transform(&note, (time * rate as f32) as u32, 0, rate) {
                let separation = (position - bounds.translation).abs() - bounds.scale * 0.5;
                assert!(separation.max_element() >= FLYTHROUGH_CLEARANCE);
            }
        }
        let template = &note;
        let blocked: Vec<_> = (48..=72)
            .flat_map(|pitch| {
                (0..8).map(move |lane| Note {
                    pitch,
                    lane,
                    ..template.clone()
                })
            })
            .collect();
        assert!(plan_flythrough(2, 1.5, 16.0, 0.0, 3, focus, 0, 0, rate, &blocked, None).is_none());
    }

    #[test]
    fn camera_motion_freezes_when_paused_and_handles_clock_wrap() {
        let mut motion = CameraMotion::default();
        motion.advance(true, u32::MAX - 2);
        motion.advance(true, 2);
        assert_eq!(motion.elapsed_frames, 5);
        motion.advance(false, 20);
        motion.advance(false, 50);
        assert_eq!(motion.elapsed_frames, 5);
        motion.advance(true, 60);
        assert_eq!(motion.elapsed_frames, 5);
        motion.advance(true, 64);
        assert_eq!(motion.elapsed_frames, 9);
    }

    #[test]
    fn camera_keeps_the_entire_keyboard_in_view() {
        let half_width = KEYBOARD_WIDTH * 0.5;
        let tangent = (PerspectiveProjection::default().fov * 0.5).tan();
        for aspect in [0.4, 390.0 / 844.0, 0.65, 0.8, 1.0, 4.0 / 3.0, 16.0 / 9.0] {
            let view = camera_transform(aspect).to_matrix().inverse();
            for x in [-half_width, half_width] {
                for y in [0.0, 0.42] {
                    for z in [0.0, 1.7] {
                        let point = view.transform_point3(Vec3::new(x, y, z));
                        let depth = -point.z * tangent;
                        assert!(
                            depth > 0.0
                                && point.x.abs() <= depth * aspect
                                && point.y.abs() <= depth,
                            "aspect={aspect}, point={point:?}"
                        );
                    }
                }
            }
        }
    }
}
