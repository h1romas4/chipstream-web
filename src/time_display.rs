//! Format playback position on the decoder's wrapping frame timeline.

/// Convert wrapping decoder frames to a nonnegative, optionally clamped position.
pub fn position_frames(now: u32, origin: u32, end: Option<u32>) -> u32 {
    let position = (now.wrapping_sub(origin) as i32).max(0) as u32;
    end.map_or(position, |end| position.min(end))
}

/// Format elapsed and total time, optionally appending the playlist position.
///
/// `rate` must be nonzero; an unknown end is displayed as `--:--`.
pub fn label(position: u32, end: Option<u32>, rate: u32, playlist: Option<&str>) -> String {
    fn format_time(frames: u32, rate: u32) -> String {
        let seconds = frames / rate;
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }

    let total = end.map_or_else(|| "--:--".to_owned(), |end| format_time(end, rate));
    let time = format!("{} / {total}", format_time(position, rate));
    match playlist {
        Some(playlist) => format!("{time}  |  {playlist}"),
        None => time,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_handles_wrapping_future_starts_and_song_end() {
        let origin = u32::MAX - 10;
        assert_eq!(position_frames(origin.wrapping_sub(1), origin, None), 0);
        assert_eq!(position_frames(origin.wrapping_add(42), origin, None), 42);
        assert_eq!(
            position_frames(origin.wrapping_add(42), origin, Some(30)),
            30
        );
    }

    #[test]
    fn label_formats_elapsed_and_unknown_or_known_duration() {
        assert_eq!(label(0, None, 48_000, None), "0:00 / --:--");
        assert_eq!(
            label(61 * 48_000, Some(3_661 * 48_000), 48_000, None),
            "1:01 / 61:01"
        );
        assert_eq!(
            label(48_000, Some(120 * 48_000), 48_000, Some("1/2")),
            "0:01 / 2:00  |  1/2"
        );
    }
}
