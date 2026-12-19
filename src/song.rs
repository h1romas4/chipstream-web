//! Format-specific song detection, metadata, headers, and duration analysis.
//!
//! Playback and piano-roll analysis share these helpers so they agree on the
//! chip layout, loop count, and fade settings. MDX is selected by filename,
//! since it does not have a signature suitable for the other formats' probe.

use chipstream::sequencer::{
    Chip, ChipFactoryRegistry, MdxSequencerOptions, PlaybackDuration, S98SequencerOptions,
    XgmSequencerOptions, create_native_ay8910, create_ym2149, measure_mdx_duration_frames,
    measure_s98_duration_frames, measure_vgm_duration_frames, measure_xgm_duration_frames,
};
use soundlog::{
    mdx::{compat::normalize_mdx_for_playback, document::MdxDocument, package::MdxPackage},
    s98::{S98Document, S98PlaybackOptions, S98VgmGenerator},
    vgm::VgmHeader,
    xgm::XgmDocument,
};

use crate::PLAYBACK_OPTIONS;

/// Register a native AY backend where supported, falling back to YM2149.
pub fn register_ay8910_factory(factories: &mut ChipFactoryRegistry) {
    factories.register(Chip::Ay8910, |config| {
        if config
            .ay8910_settings()
            .is_some_and(|settings| settings.supports_native_ay8910())
        {
            create_native_ay8910(config)
        } else {
            create_ym2149(config)
        }
    });
}

/// Song formats accepted by the player after decompression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SongFormat {
    /// VGM data, including decompressed VGZ files.
    Vgm,
    /// MDX song with an optional PDX sample bank.
    Mdx,
    /// XGM version 1.
    Xgm,
    /// S98 sound log.
    S98,
}

impl SongFormat {
    /// Detect VGM, XGM, or S98 by signature; MDX is selected by filename.
    pub fn detect(data: &[u8]) -> Result<Self, String> {
        if data.starts_with(b"Vgm ") {
            Ok(Self::Vgm)
        } else if data.starts_with(b"XGM ") {
            Ok(Self::Xgm)
        } else if data.starts_with(b"S98") {
            Ok(Self::S98)
        } else {
            Err("File is not a VGM, VGZ, MDX, XGM v1, or S98".into())
        }
    }
}

/// Build MDX playback options consistent with the VGM player.
pub fn mdx_options() -> MdxSequencerOptions {
    MdxSequencerOptions {
        playback: PLAYBACK_OPTIONS.playback,
        ..Default::default()
    }
}

/// Normalize and parse an MDX document.
pub fn mdx_document(data: &[u8]) -> Result<MdxDocument, String> {
    let normalized = normalize_mdx_for_playback(data)
        .map_err(|error| format!("Could not normalize MDX: {error}"))?;
    MdxDocument::parse(normalized.as_ref()).map_err(|error| format!("Could not read MDX: {error}"))
}

/// Normalize and parse an MDX document with its optional PDX bank.
pub fn mdx_package(data: &[u8], pdx: Option<&[u8]>) -> Result<MdxPackage, String> {
    let normalized = normalize_mdx_for_playback(data)
        .map_err(|error| format!("Could not normalize MDX: {error}"))?;
    MdxPackage::parse(normalized.as_ref(), pdx)
        .map_err(|error| format!("Could not read MDX/PDX: {error}"))
}

/// Find the dropped PDX named by the MDX, ignoring ASCII filename case.
///
/// A missing extension is treated as `.pdx`. Missing or ambiguous matches
/// and invalid names are returned as errors.
pub fn find_pdx(name: &str, files: &[String]) -> Result<usize, String> {
    let basename = name.rsplit(['/', '\\']).next().unwrap_or("");
    if basename.is_empty() || basename == "." || basename == ".." || basename.contains(':') {
        return Err(format!("Invalid PDX name: {name:?}"));
    }
    let wanted = if basename.contains('.') {
        basename.to_owned()
    } else {
        format!("{basename}.pdx")
    };
    let mut matching = files
        .iter()
        .enumerate()
        .filter(|(_, file)| file.eq_ignore_ascii_case(&wanted));
    let Some((index, _)) = matching.next() else {
        return Err(format!("PDX file {name:?} was not dropped with the MDX"));
    };
    if matching.next().is_some() {
        return Err(format!("Multiple dropped PDX files match {name:?}"));
    }
    Ok(index)
}

/// Measure the duration of a signature-detected song at the output rate.
pub fn measure_duration(data: &[u8], rate: u32) -> Result<PlaybackDuration, String> {
    measure_duration_with_format(data, None, SongFormat::detect(data)?, rate)
}

/// Measure duration using the player's loop and fade options.
///
/// The returned duration uses `rate` output frames per second and can be
/// non-finite when the format cannot determine a finite end.
pub fn measure_duration_with_format(
    data: &[u8],
    pdx: Option<&[u8]>,
    format: SongFormat,
    rate: u32,
) -> Result<PlaybackDuration, String> {
    match format {
        SongFormat::Vgm => measure_vgm_duration_frames(data, rate, PLAYBACK_OPTIONS)
            .map_err(|error| error.to_string()),
        SongFormat::Mdx => {
            measure_mdx_duration_frames(mdx_package(data, pdx)?, rate, mdx_options())
                .map_err(|error| error.to_string())
        }
        SongFormat::Xgm => {
            let document = XgmDocument::parse(data).map_err(|error| error.to_string())?;
            measure_xgm_duration_frames(
                document,
                rate,
                XgmSequencerOptions {
                    playback: PLAYBACK_OPTIONS.playback,
                    ..Default::default()
                },
            )
            .map_err(|error| error.to_string())
        }
        SongFormat::S98 => {
            let document = S98Document::parse(data).map_err(|error| error.to_string())?;
            measure_s98_duration_frames(
                document,
                rate,
                S98SequencerOptions {
                    playback: PLAYBACK_OPTIONS.playback,
                    ..Default::default()
                },
            )
            .map_err(|error| error.to_string())
        }
    }
}

/// Obtain a VGM-compatible chip header for a signature-detected song.
pub fn song_header(data: &[u8]) -> Result<VgmHeader, String> {
    song_header_with_format(data, None, SongFormat::detect(data)?)
}

/// Obtain a VGM-compatible chip header for the specified format.
///
/// Converted formats synthesize a header for the same chip configuration used
/// by playback; MDX includes OKIM6258 when its package uses PCM.
pub fn song_header_with_format(
    data: &[u8],
    pdx: Option<&[u8]>,
    format: SongFormat,
) -> Result<VgmHeader, String> {
    match format {
        SongFormat::Vgm => VgmHeader::from_bytes(data)
            .map_err(|error| format!("Could not read VGM header: {error}")),
        SongFormat::Mdx => {
            let package = mdx_package(data, pdx)?;
            let options = mdx_options();
            let mut header = VgmHeader {
                ym2151_clock: options.ym2151_clock,
                okim6258_clock: if package.drives_okim6258() {
                    options.okim6258_clock
                } else {
                    0
                },
                ..VgmHeader::default()
            };
            header.okim6258_flags.clock_divider =
                soundlog::mdx::pcm_mixer::PCM8_OKIM6258_CLOCK_DIVIDER;
            Ok(header)
        }
        SongFormat::Xgm => XgmDocument::parse(data)
            .map(|document| document.header.timing.vgm_header())
            .map_err(|error| format!("Could not read XGM: {error}")),
        SongFormat::S98 => {
            let document =
                S98Document::parse(data).map_err(|error| format!("Could not read S98: {error}"))?;
            let generator = S98VgmGenerator::new(document, S98PlaybackOptions::default())
                .map_err(|error| format!("Could not configure S98: {error}"))?;
            Ok(generator.vgm_header().clone())
        }
    }
}

/// Display title and optional composer extracted from a song.
#[derive(Debug, PartialEq, Eq)]
pub struct SongMetadata {
    /// Song title, falling back to the file name when metadata is absent.
    pub title: String,
    /// Composer when available in the song metadata.
    pub composer: Option<String>,
}

/// Read metadata from a signature-detected song.
pub fn song_metadata(song: &[u8], filename: &str) -> Result<SongMetadata, String> {
    song_metadata_with_format(song, filename, SongFormat::detect(song)?)
}

/// Read format-specific metadata, using the filename when no title is present.
pub fn song_metadata_with_format(
    song: &[u8],
    filename: &str,
    format: SongFormat,
) -> Result<SongMetadata, String> {
    let prefer_english = |english: Option<String>, original: Option<String>| {
        english.filter(|text| !text.trim().is_empty()).or(original)
    };
    let (title, author) = match format {
        SongFormat::Vgm => {
            let header = VgmHeader::from_bytes(song)
                .map_err(|error| format!("Could not read VGM header: {error}"))?;
            if header.gd3_offset == 0 {
                return Ok(SongMetadata {
                    title: filename.to_owned(),
                    composer: None,
                });
            }
            let start = header
                .gd3_offset
                .checked_add(0x14)
                .and_then(|offset| usize::try_from(offset).ok())
                .ok_or("GD3 offset is out of range")?;
            let bytes = song.get(start..).ok_or("GD3 offset exceeds the file")?;
            let gd3 = soundlog::meta::Gd3::parse(bytes)
                .map_err(|error| format!("Could not read GD3 metadata: {error}"))?;
            (
                prefer_english(gd3.track_name_en, gd3.track_name_origin),
                prefer_english(gd3.author_name_en, gd3.author_name_origin),
            )
        }
        SongFormat::Mdx => (Some(mdx_document(song)?.header.title), None),
        SongFormat::Xgm => {
            let document = XgmDocument::parse(song)
                .map_err(|error| format!("Could not read XGM metadata: {error}"))?;
            let gd3 = document
                .tracks
                .into_iter()
                .next()
                .and_then(|track| track.gd3);
            gd3.map_or((None, None), |gd3| {
                (
                    prefer_english(gd3.track_name_en, gd3.track_name_origin),
                    prefer_english(gd3.author_name_en, gd3.author_name_origin),
                )
            })
        }
        SongFormat::S98 => {
            let document = S98Document::parse(song)
                .map_err(|error| format!("Could not read S98 metadata: {error}"))?;
            let metadata = chipstream::metadata::TrackMetadata::from_s98(&document)
                .map_err(|error| format!("Could not read S98 metadata: {error}"))?;
            (metadata.title, metadata.artist)
        }
    };
    let normalize = |value: Option<String>| {
        value
            .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|text| !text.is_empty())
    };
    Ok(SongMetadata {
        title: normalize(title).unwrap_or_else(|| filename.to_owned()),
        composer: normalize(author),
    })
}

/// Extract a signature-detected song's title, falling back to its filename.
pub fn metadata_title(song: &[u8], filename: &str) -> Result<String, String> {
    let metadata = song_metadata(song, filename)?;
    Ok(match metadata.composer {
        Some(composer) => format!("{}  /  {composer}", metadata.title),
        None => metadata.title,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use soundlog::s98::{S98Builder, S98Device, S98DeviceType, S98Header, S98Version};
    use soundlog::vgm::{VgmBuilder, command::WaitSamples};
    use soundlog::xgm::{XgmBuilder, XgmCommand, XgmTiming, XgmTrack};

    #[test]
    fn resolves_named_pdx_without_adding_it_to_song_format_detection() {
        let files = vec!["other.pdx".into(), "BANK.PDX".into()];
        assert_eq!(find_pdx(r"PCM\bank", &files).unwrap(), 1);
        assert_eq!(find_pdx("bank.pdx", &files).unwrap(), 1);
        assert!(find_pdx("missing", &files).is_err());
        assert!(find_pdx("folder/", &files).is_err());
        assert!(find_pdx("C:bank", &files).is_err());
        assert!(find_pdx("bank", &["bank.pdx".into(), "BANK.PDX".into()]).is_err());
        assert!(SongFormat::detect(b"invalid").is_err());
    }

    #[test]
    fn detects_mdx_and_validates_the_pdx_and_metadata() {
        let mdx = include_bytes!("../../chipstream/crates/chipstream/assets/mdx/mdx_fm_loop.mdx");
        let pdx = include_bytes!("../../chipstream/crates/chipstream/assets/mdx/mdx_fm_loop.pdx");
        assert_eq!(
            mdx_document(mdx).unwrap().header.pdx_name.as_deref(),
            Some("mdx_fm_loop.pdx")
        );
        assert!(
            song_header_with_format(mdx, Some(pdx), SongFormat::Mdx)
                .unwrap()
                .okim6258_clock
                > 0
        );
        assert_eq!(
            song_header_with_format(mdx, None, SongFormat::Mdx)
                .unwrap()
                .okim6258_clock,
            0
        );
        assert!(song_header_with_format(mdx, Some(b"invalid"), SongFormat::Mdx).is_err());
        assert!(
            !song_metadata_with_format(mdx, "song.mdx", SongFormat::Mdx)
                .unwrap()
                .title
                .is_empty()
        );
        assert!(mdx_document(b"invalid").is_err());
    }

    #[test]
    fn duration_is_available_before_piano_roll_reaches_the_end() {
        let mut builder = VgmBuilder::new();
        for _ in 0..12 {
            builder.add_vgm_command(WaitSamples(44_100));
        }
        let data: Vec<u8> = builder.finalize().try_into().unwrap();
        let snapshot = crate::piano_roll::Preview::new(&data, 48_000)
            .unwrap()
            .scan(0, 9 * 48_000)
            .unwrap();
        assert!(!snapshot.done);
        assert_eq!(
            measure_duration(&data, 48_000).unwrap(),
            PlaybackDuration::Finite(12 * 48_000)
        );
    }

    #[test]
    fn vgm_metadata_separates_composer_and_falls_back_to_filename() {
        let original = include_bytes!("../assets/vgm/nanodrive-theme.vgm");
        let mut song = original.to_vec();
        let gd3 = soundlog::meta::Gd3 {
            track_name_en: Some(" Track \n Name ".into()),
            track_name_origin: Some("Original title".into()),
            author_name_en: Some(" Composer ".into()),
            ..Default::default()
        };
        let offset = (song.len() as u32 - 0x14).to_le_bytes();
        song[0x14..0x18].copy_from_slice(&offset);
        song.extend_from_slice(&gd3.to_bytes());
        assert_eq!(
            song_metadata(&song, "file.vgm").unwrap(),
            SongMetadata {
                title: "Track Name".into(),
                composer: Some("Composer".into()),
            }
        );
        assert_eq!(
            metadata_title(&song, "file.vgm").unwrap(),
            "Track Name  /  Composer"
        );

        let mut no_english = original.to_vec();
        let offset = (no_english.len() as u32 - 0x14).to_le_bytes();
        no_english[0x14..0x18].copy_from_slice(&offset);
        no_english.extend_from_slice(
            &soundlog::meta::Gd3 {
                track_name_en: Some("  ".into()),
                track_name_origin: Some("日本語の曲名".into()),
                author_name_origin: Some("作曲者".into()),
                ..Default::default()
            }
            .to_bytes(),
        );
        assert_eq!(
            song_metadata(&no_english, "file.vgm").unwrap(),
            SongMetadata {
                title: "日本語の曲名".into(),
                composer: Some("作曲者".into()),
            }
        );
        no_english[0x14..0x18].fill(0);
        assert_eq!(
            song_metadata(&no_english, "file.vgm").unwrap(),
            SongMetadata {
                title: "file.vgm".into(),
                composer: None
            }
        );
        no_english[0x14..0x18].fill(0xff);
        assert!(song_metadata(&no_english, "file.vgm").is_err());
    }

    #[test]
    fn xgm_and_s98_titles_use_first_track_and_tags() {
        let mut xgm = XgmBuilder::new(XgmTiming::Ntsc);
        for title in [" First ", "Second"] {
            xgm.add_track(XgmTrack {
                commands: vec![XgmCommand::End],
                gd3: Some(soundlog::meta::Gd3 {
                    track_name_en: Some(title.into()),
                    author_name_en: Some(" Composer ".into()),
                    ..Default::default()
                }),
            });
        }
        let xgm = xgm.finalize().unwrap().to_bytes().unwrap();
        assert_eq!(
            song_metadata(&xgm, "song.xgm").unwrap(),
            SongMetadata {
                title: "First".into(),
                composer: Some("Composer".into())
            }
        );
        assert_eq!(SongFormat::detect(&xgm).unwrap(), SongFormat::Xgm);
        assert_eq!(song_header(&xgm).unwrap().chip_instances().0.len(), 2);

        let mut header = S98Header::new(S98Version::V3);
        header
            .devices
            .push(S98Device::new(S98DeviceType::Ym2151, 3_579_545));
        let mut s98 = S98Builder::new(header);
        s98.set_tag(b"[S98]\xef\xbb\xbftitle= S98 Title \nartist= Artist\n".to_vec());
        let s98 = s98.finalize().unwrap().to_bytes().unwrap();
        assert_eq!(
            song_metadata(&s98, "song.s98").unwrap(),
            SongMetadata {
                title: "S98 Title".into(),
                composer: Some("Artist".into())
            }
        );
        assert_eq!(SongFormat::detect(&s98).unwrap(), SongFormat::S98);
        assert_eq!(song_header(&s98).unwrap().chip_instances().0.len(), 1);
        assert!(song_header(b"S983").is_err());
    }

    #[test]
    fn xgm_metadata_uses_original_language_when_english_is_empty() {
        let mut xgm = XgmBuilder::new(XgmTiming::Ntsc);
        xgm.add_track(XgmTrack {
            commands: vec![XgmCommand::End],
            gd3: Some(soundlog::meta::Gd3 {
                track_name_origin: Some("日本語の曲名".into()),
                author_name_en: Some(" ".into()),
                author_name_origin: Some("作曲者".into()),
                ..Default::default()
            }),
        });
        let data = xgm.finalize().unwrap().to_bytes().unwrap();
        assert_eq!(
            song_metadata(&data, "song.xgm").unwrap(),
            SongMetadata {
                title: "日本語の曲名".into(),
                composer: Some("作曲者".into()),
            }
        );
    }

    #[test]
    fn s98_rejects_unrepresentable_device_settings() {
        let mut header = S98Header::new(S98Version::V3);
        let mut device = S98Device::new(S98DeviceType::Ym2151, 3_579_545);
        device.pan = 1;
        header.devices.push(device);
        let data = S98Builder::new(header)
            .finalize()
            .unwrap()
            .to_bytes()
            .unwrap();
        assert!(song_header(&data).is_err());
    }
}
