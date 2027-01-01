//! Playlist navigation and wrapping output-frame boundary checks.

use std::collections::VecDeque;

pub(crate) const YM2608_ROM_NAME: &str = "ym2608_adpcm_rom.bin";
pub(crate) const YMF278B_ROM_NAME: &str = "yrw801.rom";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DroppedFileKind {
    Song,
    Pdx,
    RhythmRom,
    Ymf278bRom,
}

pub(crate) fn dropped_file_kind(name: &str) -> Option<DroppedFileKind> {
    if name.eq_ignore_ascii_case(YM2608_ROM_NAME) {
        return Some(DroppedFileKind::RhythmRom);
    }
    if name.eq_ignore_ascii_case(YMF278B_ROM_NAME) {
        return Some(DroppedFileKind::Ymf278bRom);
    }
    let (_, extension) = name.rsplit_once('.')?;
    if ["vgm", "vgz", "mdx", "xgm", "s98"]
        .iter()
        .any(|supported| extension.eq_ignore_ascii_case(supported))
    {
        Some(DroppedFileKind::Song)
    } else if extension.eq_ignore_ascii_case("pdx") {
        Some(DroppedFileKind::Pdx)
    } else {
        None
    }
}

/// Keep the latest decoder-started track and any later scheduled tracks.
///
/// Entries without an origin are retained. Frame comparisons use wrapping
/// arithmetic, so compared positions must be less than half the counter range
/// apart.
pub(crate) fn retain_latest_started<T>(
    messages: &mut VecDeque<T>,
    output_frame: u32,
    origin: impl Fn(&T) -> Option<u32>,
) {
    if let Some(latest) = messages.iter().rposition(|message| {
        origin(message).is_some_and(|frame| output_frame.wrapping_sub(frame) as i32 >= 0)
    }) {
        let mut index = 0;
        messages.retain(|message| {
            let keep = index >= latest || origin(message).is_none();
            index += 1;
            keep
        });
    }
}

/// Test a song's end plus gap against the decoder's wrapping frame counter.
///
/// A preview end takes precedence over a measured end; neither being known
/// leaves the boundary unreached.
pub(crate) fn reached_boundary(
    output_frame: u32,
    origin: u32,
    preview_end: Option<u32>,
    measured_end: Option<u32>,
    gap: u32,
) -> bool {
    let Some(end) = preview_end.or(measured_end) else {
        return false;
    };
    let target = origin.wrapping_add(end).wrapping_add(gap);
    output_frame.wrapping_sub(target) as i32 >= 0
}

/// Nonempty ordered collection with a forward-only current position.
pub(crate) struct Playlist<T> {
    /// Entries in the order supplied by the user.
    files: Vec<T>,
    /// Index of the entry currently presented to the user.
    index: usize,
}

impl<T> Playlist<T> {
    /// Create a playlist, rejecting an empty collection.
    pub(crate) fn new(files: Vec<T>) -> Option<Self> {
        (!files.is_empty()).then_some(Self { files, index: 0 })
    }

    pub(crate) fn current(&self) -> &T {
        &self.files[self.index]
    }

    pub(crate) fn has_next(&self) -> bool {
        self.index + 1 < self.files.len()
    }

    pub(crate) fn next(&self) -> Option<&T> {
        self.files.get(self.index + 1)
    }

    pub(crate) fn remaining(&self) -> &[T] {
        &self.files[self.index + 1..]
    }

    pub(crate) fn index(&self) -> usize {
        self.index
    }

    /// Advance to a later valid index and return its entry.
    pub(crate) fn advance_to(&mut self, index: usize) -> Option<&T> {
        if index <= self.index || index >= self.files.len() {
            return None;
        }
        self.index = index;
        Some(self.current())
    }

    pub(crate) fn advance(&mut self) -> Option<&T> {
        self.advance_to(self.index + 1)
    }

    /// Return to the first entry after completing a multi-song playlist.
    pub(crate) fn rewind(&mut self) -> Option<&T> {
        if self.index == 0 {
            return None;
        }
        self.index = 0;
        Some(self.current())
    }

    pub(crate) fn position(&self) -> String {
        format!("{}/{}", self.index + 1, self.files.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_order_and_stops_at_the_last_file() {
        assert!(Playlist::<u8>::new(Vec::new()).is_none());
        let mut playlist = Playlist::new(vec!["first", "second", "third"]).unwrap();
        assert!(playlist.has_next());
        assert_eq!(playlist.next(), Some(&"second"));
        assert_eq!(playlist.remaining(), &["second", "third"]);
        assert_eq!(
            (*playlist.current(), playlist.position().as_str()),
            ("first", "1/3")
        );
        assert_eq!(playlist.advance(), Some(&"second"));
        assert_eq!(playlist.index(), 1);
        assert_eq!(playlist.position(), "2/3");
        assert_eq!(playlist.advance(), Some(&"third"));
        assert!(!playlist.has_next());
        assert_eq!(playlist.next(), None);
        assert_eq!(playlist.advance(), None);
        assert_eq!(
            (*playlist.current(), playlist.position().as_str()),
            ("third", "3/3")
        );
    }

    #[test]
    fn catches_up_to_a_later_playing_track() {
        let mut playlist = Playlist::new(vec![1, 2, 3, 4]).unwrap();
        assert_eq!(playlist.advance_to(2), Some(&3));
        assert_eq!(playlist.position(), "3/4");
        assert_eq!(playlist.advance_to(1), None);
        assert_eq!(playlist.advance_to(4), None);
        assert_eq!(playlist.current(), &3);
    }

    #[test]
    fn rewind_prepares_the_first_song_and_restores_next_navigation() {
        let mut playlist = Playlist::new(vec!["first", "second", "third"]).unwrap();
        assert_eq!(playlist.rewind(), None);
        assert_eq!(playlist.advance_to(2), Some(&"third"));
        assert_eq!(playlist.rewind(), Some(&"first"));
        assert_eq!(playlist.position(), "1/3");
        assert_eq!(playlist.next(), Some(&"second"));
        assert_eq!(playlist.remaining(), &["second", "third"]);
        assert_eq!(playlist.rewind(), None);
    }

    #[test]
    fn classifies_supported_files_without_accepting_other_extensions() {
        for name in ["a.VGM", "b.vgz", "c.Mdx", "d.xgm", "e.S98"] {
            assert_eq!(dropped_file_kind(name), Some(DroppedFileKind::Song));
        }
        assert_eq!(dropped_file_kind("bank.PDX"), Some(DroppedFileKind::Pdx));
        assert_eq!(
            dropped_file_kind("YM2608_ADPCM_ROM.BIN"),
            Some(DroppedFileKind::RhythmRom)
        );
        assert_eq!(
            dropped_file_kind("YRW801.ROM"),
            Some(DroppedFileKind::Ymf278bRom)
        );
        for name in ["notes.txt", "song.vgm.bak", "song", "pdx", "other.bin", ""] {
            assert_eq!(dropped_file_kind(name), None);
        }
    }

    #[test]
    fn retains_only_latest_audible_track_and_future_tracks() {
        let mut messages = VecDeque::from([None, Some(100), Some(200), Some(300)]);
        retain_latest_started(&mut messages, 250, |item| *item);
        assert_eq!(messages, VecDeque::from([None, Some(200), Some(300)]));
        retain_latest_started(&mut messages, 300, |item| *item);
        assert_eq!(messages, VecDeque::from([None, Some(300)]));
    }

    #[test]
    fn retains_correct_track_across_output_frame_wrap() {
        let mut messages = VecDeque::from([Some(u32::MAX - 10), Some(20), Some(40)]);
        retain_latest_started(&mut messages, 25, |item| *item);
        assert_eq!(messages, VecDeque::from([Some(20), Some(40)]));
    }

    #[test]
    fn boundary_uses_measured_duration_before_preview_finishes() {
        assert!(!reached_boundary(1_249, 100, None, Some(1_000), 150));
        assert!(reached_boundary(1_250, 100, None, Some(1_000), 150));
        assert!(!reached_boundary(2_000, 100, None, None, 150));
        assert!(!reached_boundary(1_250, 100, Some(1_100), Some(1_000), 150));
    }

    #[test]
    fn boundary_handles_wrapping_output_frames() {
        let origin = u32::MAX - 99;
        assert!(!reached_boundary(149, origin, None, Some(200), 50));
        assert!(reached_boundary(150, origin, None, Some(200), 50));
    }
}
