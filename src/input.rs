//! Pointer routing shared by the browser controls and their tests.

use bevy::prelude::{Rect, Vec2};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PointerTarget {
    Start,
    Practice,
    Panel,
    Scene,
}

pub(crate) fn pointer_target(
    position: Vec2,
    start_bounds: Option<Rect>,
    practice_area: Option<(Vec2, f32)>,
    panel_bounds: Option<Rect>,
) -> PointerTarget {
    if start_bounds.is_some_and(|rect| rect.contains(position)) {
        PointerTarget::Start
    } else if practice_area.is_some_and(|(center, radius)| {
        chipstream_web::practice::tap_area_contains(center, radius, position)
    }) {
        PointerTarget::Practice
    } else if panel_bounds.is_some_and(|rect| rect.contains(position)) {
        PointerTarget::Panel
    } else {
        PointerTarget::Scene
    }
}

pub(crate) fn pointer_starts_or_resumes(running: bool, ended: bool) -> bool {
    !running || ended
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_takes_precedence_over_panel_and_practice() {
        let bounds = Rect::from_center_size(Vec2::ZERO, Vec2::splat(100.0));
        let practice = Some((Vec2::ZERO, 30.0));
        assert_eq!(
            pointer_target(Vec2::ZERO, Some(bounds), practice, Some(bounds)),
            PointerTarget::Start
        );
        assert_eq!(
            pointer_target(Vec2::ZERO, None, practice, Some(bounds)),
            PointerTarget::Practice
        );
        assert_eq!(
            pointer_target(Vec2::ZERO, None, None, Some(bounds)),
            PointerTarget::Panel
        );
        assert_eq!(
            pointer_target(Vec2::splat(100.0), Some(bounds), practice, Some(bounds)),
            PointerTarget::Scene
        );
    }

    #[test]
    fn pointer_can_start_resume_or_restart_but_never_pause() {
        assert!(pointer_starts_or_resumes(false, false));
        assert!(pointer_starts_or_resumes(false, true));
        assert!(pointer_starts_or_resumes(true, true));
        assert!(!pointer_starts_or_resumes(true, false));
    }
}
