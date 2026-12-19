//! Timing and pitch-direction judgments for the focused piano-roll voice.

use std::{collections::HashSet, ops::RangeInclusive};

use crate::piano_roll::Note;

/// Maximum timing error accepted for a successful judgment.
pub const GREAT_WINDOW_MS: u64 = 150;
const PERFECT_WINDOW_MS: u64 = 50;

/// Test whether a pointer lies inside the circular touch control.
pub fn tap_area_contains(center: bevy::math::Vec2, radius: f32, point: bevy::math::Vec2) -> bool {
    radius > 0.0 && center.distance_squared(point) <= radius * radius
}

/// Pitch direction requested by the player's input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// Accept any pitch direction.
    Any,
    /// Move to a pitch below the previous note.
    Lower,
    /// Repeat a pitch or move back toward the last outer-key anchor.
    Same,
    /// Move to a pitch above the previous note.
    Higher,
}

/// Accuracy of a successful note judgment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grade {
    /// Hit within the wider timing window.
    Great,
    /// Hit within the narrower timing window.
    Perfect,
}

/// Tracks successful notes and pitch anchors for one practice session.
#[derive(Default)]
pub struct Judge {
    /// Whether an input has already been attempted in the current session.
    pressed: bool,
    /// Notes already accepted, so they cannot be scored twice.
    hit_notes: HashSet<u64>,
    /// Last successful lower/higher input and its pitch.
    anchor: Option<(Direction, u8)>,
}

impl Judge {
    /// Reset input and pitch anchors without discarding existing hit notes.
    pub fn reset_input(&mut self) {
        self.pressed = false;
        self.anchor = None;
    }

    /// Return whether a note has already been scored.
    pub fn is_hit(&self, id: u64) -> bool {
        self.hit_notes.contains(&id)
    }

    /// Discard hit identifiers once their notes leave the retained preview.
    pub fn retain_notes(&mut self, notes: &[Note]) {
        self.hit_notes
            .retain(|id| notes.iter().any(|note| note.id == *id));
    }

    /// Judge the closest note in the focused lane against timing and direction.
    ///
    /// `position` is relative to the song origin in `sample_rate` frames.
    /// The first input bypasses the direction check; later successful notes
    /// cannot be scored again until they leave the retained preview.
    pub fn press<'a>(
        &mut self,
        notes: &'a [Note],
        lane: u16,
        position: i64,
        sample_rate: u32,
        pitches: RangeInclusive<u8>,
        direction: Direction,
    ) -> Option<(&'a Note, Grade)> {
        let first = !self.pressed;
        self.pressed = true;
        if sample_rate == 0 {
            return None;
        }
        let note = notes
            .iter()
            .filter(|note| note.lane == lane && pitches.contains(&note.pitch))
            .min_by_key(|note| {
                (
                    (i64::from(note.start) - position).unsigned_abs(),
                    note.start,
                    note.id,
                )
            })?;
        let distance = (i64::from(note.start) - position).unsigned_abs();
        let matches_direction = note.previous_pitch.is_none_or(|previous| match direction {
            Direction::Any => true,
            Direction::Lower => note.pitch < previous,
            Direction::Higher => note.pitch > previous,
            Direction::Same => {
                note.pitch == previous
                    || self.anchor.is_some_and(|(anchor, pitch)| match anchor {
                        Direction::Lower => note.pitch > pitch,
                        Direction::Higher => note.pitch < pitch,
                        Direction::Same | Direction::Any => false,
                    })
            }
        });
        if distance * 1000 > u64::from(sample_rate) * GREAT_WINDOW_MS
            || self.hit_notes.contains(&note.id)
            || (!first && !matches_direction)
        {
            return None;
        }
        self.hit_notes.insert(note.id);
        if matches!(direction, Direction::Lower | Direction::Higher) {
            self.anchor = Some((direction, note.pitch));
        }
        let grade = if distance * 1000 <= u64::from(sample_rate) * PERFECT_WINDOW_MS {
            Grade::Perfect
        } else {
            Grade::Great
        };
        Some((note, grade))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tap_area_is_circular_including_its_edge() {
        use bevy::math::Vec2;
        let center = Vec2::new(40.0, 60.0);
        assert!(tap_area_contains(center, 20.0, center));
        assert!(tap_area_contains(
            center,
            20.0,
            center + Vec2::new(20.0, 0.0)
        ));
        assert!(!tap_area_contains(
            center,
            20.0,
            center + Vec2::new(20.0, 20.0)
        ));
        assert!(!tap_area_contains(center, 0.0, center));
    }

    fn note(id: u64, pitch: u8, previous_pitch: Option<u8>, start: u32) -> Note {
        Note {
            id,
            pitch,
            previous_pitch,
            channel: 0,
            lane: 0,
            lanes: 8,
            start,
            end: Some(start + 1),
        }
    }

    #[test]
    fn timing_windows_are_inclusive_on_both_sides() {
        let notes = [note(0, 60, Some(50), 48_000)];
        for (offset, expected) in [
            (-7201, None),
            (-7200, Some(Grade::Great)),
            (-2401, Some(Grade::Great)),
            (-2400, Some(Grade::Perfect)),
            (2400, Some(Grade::Perfect)),
            (2401, Some(Grade::Great)),
            (7200, Some(Grade::Great)),
            (7201, None),
        ] {
            let result = Judge::default().press(
                &notes,
                0,
                48_000 + offset,
                48_000,
                21..=108,
                Direction::Lower,
            );
            assert_eq!(result.map(|(_, grade)| grade), expected, "{offset}");
        }
    }

    #[test]
    fn direction_uses_previous_chart_note_even_after_a_miss() {
        let notes = [
            note(0, 60, None, 1000),
            note(1, 64, Some(60), 2000),
            note(2, 62, Some(64), 3000),
            note(3, 62, Some(62), 4000),
            note(4, 70, Some(62), 5000),
        ];
        let mut judge = Judge::default();
        assert!(
            judge
                .press(&notes, 0, 1000, 1000, 21..=108, Direction::Lower)
                .is_some()
        );
        assert!(
            judge
                .press(&notes, 0, 2000, 1000, 21..=108, Direction::Lower)
                .is_none()
        );
        assert!(
            judge
                .press(&notes, 0, 3000, 1000, 21..=108, Direction::Lower)
                .is_some()
        );
        assert!(
            judge
                .press(&notes, 0, 4000, 1000, 21..=108, Direction::Same)
                .is_some()
        );
        assert!(
            judge
                .press(&notes, 0, 4000, 1000, 21..=108, Direction::Same)
                .is_none()
        );
        assert!(
            judge
                .press(&notes, 0, 5000, 1000, 21..=108, Direction::Higher)
                .is_some()
        );
    }

    #[test]
    fn selects_closest_visible_note_in_focused_lane() {
        let mut other = note(1, 60, None, 1000);
        other.lane = 1;
        let notes = [other, note(2, 109, None, 1000), note(3, 60, None, 1020)];
        let mut judge = Judge::default();
        let (hit, _) = judge
            .press(&notes, 0, 1000, 1000, 21..=108, Direction::Higher)
            .unwrap();
        assert_eq!(hit.id, 3);
    }

    #[test]
    fn same_key_uses_last_successful_outer_key_as_anchor() {
        let notes = [
            note(0, 72, None, 1000),
            note(1, 69, Some(72), 2000),
            note(2, 70, Some(69), 3000),
            note(3, 75, Some(70), 4000),
            note(4, 71, Some(75), 5000),
            note(5, 60, Some(71), 6000),
            note(6, 65, Some(60), 7000),
            note(7, 66, Some(65), 8000),
            note(8, 59, Some(66), 9000),
        ];
        let mut judge = Judge::default();
        let mut hit = |index: usize, direction| {
            judge
                .press(
                    &notes,
                    0,
                    i64::from(notes[index].start),
                    1000,
                    21..=108,
                    direction,
                )
                .is_some()
        };
        assert!(hit(0, Direction::Higher));
        assert!(hit(1, Direction::Same));
        assert!(hit(2, Direction::Same));
        assert!(!hit(3, Direction::Lower));
        assert!(hit(4, Direction::Same));
        assert!(hit(5, Direction::Lower));
        assert!(hit(6, Direction::Same));
        assert!(hit(7, Direction::Same));
        assert!(!hit(8, Direction::Same));
    }

    #[test]
    fn same_key_without_an_anchor_requires_the_same_pitch() {
        let notes = [
            note(0, 60, None, 1000),
            note(1, 62, Some(60), 2000),
            note(2, 62, Some(62), 3000),
        ];
        let mut judge = Judge::default();
        assert!(
            judge
                .press(&notes, 0, 1000, 1000, 21..=108, Direction::Same)
                .is_some()
        );
        assert!(
            judge
                .press(&notes, 0, 2000, 1000, 21..=108, Direction::Same)
                .is_none()
        );
        assert!(
            judge
                .press(&notes, 0, 3000, 1000, 21..=108, Direction::Same)
                .is_some()
        );
    }

    #[test]
    fn any_key_ignores_pitch_but_preserves_the_outer_key_anchor() {
        let notes = [
            note(0, 72, None, 1000),
            note(1, 75, Some(72), 2000),
            note(2, 69, Some(75), 3000),
            note(3, 80, Some(69), 4000),
            note(4, 74, Some(80), 5000),
        ];
        let mut judge = Judge::default();
        assert!(
            judge
                .press(&notes, 0, 1000, 1000, 21..=108, Direction::Higher)
                .is_some()
        );
        assert!(
            judge
                .press(&notes, 0, 2151, 1000, 21..=108, Direction::Any)
                .is_none()
        );
        assert_eq!(
            judge
                .press(&notes, 0, 2080, 1000, 21..=108, Direction::Any)
                .map(|(_, grade)| grade),
            Some(Grade::Great)
        );
        assert!(
            judge
                .press(&notes, 0, 3000, 1000, 21..=108, Direction::Same)
                .is_some()
        );
        assert_eq!(
            judge
                .press(&notes, 0, 4000, 1000, 21..=108, Direction::Any)
                .map(|(_, grade)| grade),
            Some(Grade::Perfect)
        );
        assert!(
            judge
                .press(&notes, 0, 4000, 1000, 21..=108, Direction::Any)
                .is_none()
        );
        assert!(
            judge
                .press(&notes, 0, 5000, 1000, 21..=108, Direction::Same)
                .is_none()
        );
    }

    #[test]
    fn any_key_counts_as_the_first_press() {
        let notes = [note(0, 60, Some(50), 1000), note(1, 65, Some(60), 2000)];
        let mut judge = Judge::default();
        assert!(
            judge
                .press(&notes, 0, 1000, 1000, 21..=108, Direction::Any)
                .is_some()
        );
        assert!(
            judge
                .press(&notes, 0, 2000, 1000, 21..=108, Direction::Lower)
                .is_none()
        );
    }

    #[test]
    fn focus_reset_preserves_hit_notes_until_they_leave_the_preview() {
        let notes = [note(0, 60, None, 1000), note(1, 65, Some(60), 2000)];
        let mut judge = Judge::default();
        assert!(
            judge
                .press(&notes, 0, 1000, 1000, 21..=108, Direction::Any)
                .is_some()
        );
        judge.reset_input();
        assert!(judge.is_hit(0));
        assert!(
            judge
                .press(&notes, 0, 2000, 1000, 21..=108, Direction::Lower)
                .is_some()
        );
        assert!(
            judge
                .press(&notes, 0, 1000, 1000, 21..=108, Direction::Any)
                .is_none()
        );
        judge.retain_notes(&notes[1..]);
        assert!(!judge.is_hit(0));
        assert!(judge.is_hit(1));
    }
}
