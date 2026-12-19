//! Smoothly rearrange piano-roll lanes when a voice is focused.

const TRANSITION_SECONDS: f32 = 0.45;

/// Interpolate from the current lane positions to a newly focused ordering.
#[derive(Default)]
pub struct LaneLayout {
    /// Current visual position of each lane.
    positions: Vec<f32>,
    /// Positions captured at the start of the current transition.
    from: Vec<f32>,
    /// Lane moved to the bottom, or `None` for the original order.
    focus: Option<u16>,
    /// Time elapsed in the current transition, in seconds.
    elapsed: f32,
}

impl LaneLayout {
    /// Return the number of lanes currently tracked.
    pub fn len(&self) -> usize {
        self.positions.len()
    }

    /// Rebuild on lane-count changes and smoothly approach the focused order.
    pub fn update(&mut self, lanes: usize, focus: Option<u16>, delta: f32) {
        if self.len() != lanes {
            self.positions = (0..lanes).map(|lane| lane as f32).collect();
            self.from.clone_from(&self.positions);
            self.focus = None;
            self.elapsed = TRANSITION_SECONDS;
        }
        if self.focus != focus {
            self.from.clone_from(&self.positions);
            self.focus = focus;
            self.elapsed = 0.0;
        }
        self.elapsed = (self.elapsed + delta).min(TRANSITION_SECONDS);
        let t = self.elapsed / TRANSITION_SECONDS;
        let blend = t * t * (3.0 - 2.0 * t);
        for (lane, position) in self.positions.iter_mut().enumerate() {
            let target = match self.focus {
                Some(focus) if lane == usize::from(focus) => 0,
                Some(focus) if lane < usize::from(focus) => lane + 1,
                _ => lane,
            };
            *position = self.from[lane] + (target as f32 - self.from[lane]) * blend;
        }
    }

    /// Return a lane's interpolated position, or its original index if absent.
    pub fn position(&self, lane: u16) -> f32 {
        self.positions
            .get(usize::from(lane))
            .copied()
            .unwrap_or(f32::from(lane))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_moves_to_bottom_and_restores_the_original_order() {
        let mut layout = LaneLayout::default();
        layout.update(4, None, 0.0);
        layout.update(4, Some(2), TRANSITION_SECONDS / 2.0);
        assert_eq!(layout.position(0), 0.5);
        assert_eq!(layout.position(1), 1.5);
        assert_eq!(layout.position(2), 1.0);
        assert_eq!(layout.position(3), 3.0);
        layout.update(4, Some(2), TRANSITION_SECONDS);
        assert_eq!(
            (layout.position(0), layout.position(1), layout.position(2)),
            (1.0, 2.0, 0.0)
        );
        layout.update(4, None, TRANSITION_SECONDS);
        assert_eq!(
            (layout.position(0), layout.position(1), layout.position(2)),
            (0.0, 1.0, 2.0)
        );
    }

    #[test]
    fn changing_focus_mid_transition_starts_from_the_visible_positions() {
        let mut layout = LaneLayout::default();
        layout.update(4, Some(3), TRANSITION_SECONDS / 2.0);
        let before = (layout.position(0), layout.position(2), layout.position(3));
        layout.update(4, Some(1), 0.0);
        assert_eq!(
            (layout.position(0), layout.position(2), layout.position(3)),
            before
        );
        layout.update(4, Some(1), TRANSITION_SECONDS);
        assert_eq!(
            (
                layout.position(0),
                layout.position(1),
                layout.position(2),
                layout.position(3)
            ),
            (1.0, 0.0, 2.0, 3.0)
        );
    }
}
