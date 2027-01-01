//! File loading, metadata, and asynchronous song analysis.

use std::{
    io::Read,
    sync::{
        Arc,
        mpsc::{self, TryRecvError},
    },
};

#[cfg(not(target_arch = "wasm32"))]
use crate::native::read_file;
use chipstream_web::{
    piano_roll::Preview,
    practice,
    song::{
        SongFormat, SongMetadata, find_pdx, mdx_document, measure_duration_with_format,
        song_metadata_with_format,
    },
};
use flate2::read::GzDecoder;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen_futures::JsFuture;

use crate::{
    Analysis, File, LoadedSong, MAX_ROM_BYTES, OUTPUT_RATE, PREVIEW_BUFFER_SECONDS, TRAIL_SECONDS,
    YM2608_ROM_NAME, YMF278B_ROM_NAME,
};

/// Decompress gzip data if necessary and validate a non-MDX song signature.
pub(super) fn load_song(data: &[u8]) -> Result<Arc<[u8]>, String> {
    let song = if data.starts_with(b"\x1f\x8b") {
        let mut song = Vec::new();
        GzDecoder::new(data)
            .read_to_end(&mut song)
            .map_err(|error| format!("Could not decompress song: {error}"))?;
        song
    } else {
        data.to_vec()
    };
    SongFormat::detect(&song)?;
    Ok(song.into())
}

/// Read display metadata, falling back to the filename on error.
pub(super) fn display_metadata(song: &LoadedSong, filename: &str) -> SongMetadata {
    match song_metadata_with_format(&song.data, filename, song.format) {
        Ok(metadata) => metadata,
        Err(error) => {
            bevy::log::warn!("{filename}: {error}");
            SongMetadata {
                title: filename.to_owned(),
                composer: None,
            }
        }
    }
}

/// Start independent piano-roll and duration workers.
///
/// Preview requests retain enough history for practice judgments and scan
/// beyond the visible window. Duration measurement is optional: failures are
/// logged and the completed preview can still supply the song end.
pub(super) fn start_analysis(song: Arc<LoadedSong>) -> Result<Analysis, String> {
    let (requests, positions) = mpsc::channel::<u32>();
    let (results, receiver) = mpsc::channel();
    let duration_song = Arc::clone(&song);
    wasm_thread::Builder::new()
        .name("piano-roll-analysis".into())
        .spawn(move || {
            let mut preview = match Preview::new_with_format(
                &song.data,
                song.pdx.as_deref(),
                song.format,
                OUTPUT_RATE,
            ) {
                Ok(preview) => preview,
                Err(error) => {
                    let _ = results.send(Err(error));
                    return;
                }
            };
            while let Ok(position) = positions.recv() {
                let history = (u64::from(OUTPUT_RATE) * practice::GREAT_WINDOW_MS / 1000) as u32;
                let start = position.saturating_sub(history);
                let result = preview.scan(
                    start,
                    OUTPUT_RATE * (TRAIL_SECONDS + PREVIEW_BUFFER_SECONDS) + position - start,
                );
                let failed = result.is_err();
                if results.send(result).is_err() || failed {
                    break;
                }
            }
        })
        .map_err(|error| format!("Could not start piano roll analysis: {error}"))?;
    requests
        .send(0)
        .map_err(|error| format!("Could not request piano roll analysis: {error}"))?;
    let (duration_sender, duration_receiver) = mpsc::channel();
    let duration_results = match wasm_thread::Builder::new()
        .name("song-duration".into())
        .spawn(move || {
            let _ = duration_sender.send(measure_duration_with_format(
                &duration_song.data,
                duration_song.pdx.as_deref(),
                duration_song.format,
                OUTPUT_RATE,
            ));
        }) {
        Ok(_) => Some(duration_receiver),
        Err(error) => {
            bevy::log::warn!("Could not start duration analysis: {error}");
            None
        }
    };
    Ok(Analysis {
        requests,
        results: receiver,
        duration_results,
        duration: None,
        requested: 0,
        pending: true,
        ready: false,
        done: false,
    })
}

/// Collect the measured duration without blocking the UI.
pub(super) fn poll_duration(analysis: &mut Analysis) {
    let Some(receiver) = &analysis.duration_results else {
        return;
    };
    match receiver.try_recv() {
        Ok(Ok(duration)) => {
            analysis.duration = duration.finite_frames().or(analysis.duration);
            analysis.duration_results = None;
        }
        Ok(Err(error)) => {
            bevy::log::warn!("Could not measure song duration: {error}");
            analysis.duration_results = None;
        }
        Err(TryRecvError::Disconnected) => {
            bevy::log::warn!("Song duration worker stopped");
            analysis.duration_results = None;
        }
        Err(TryRecvError::Empty) => {}
    }
}

/// Read one browser file into memory.
#[cfg(target_arch = "wasm32")]
async fn read_file(file: &File) -> Result<Vec<u8>, String> {
    JsFuture::from(file.array_buffer())
        .await
        .map(|buffer| js_sys::Uint8Array::new(&buffer).to_vec())
        .map_err(|error| format!("Could not read {}: {error:?}", file.name()))
}

async fn read_rom(file: Option<&File>, name: &str) -> Result<Option<Arc<[u8]>>, String> {
    let Some(file) = file else {
        return Ok(None);
    };
    #[cfg(target_arch = "wasm32")]
    let size = file.size() as u64;
    #[cfg(not(target_arch = "wasm32"))]
    let size = file.size().await?;
    if size == 0 || size > MAX_ROM_BYTES {
        return Err(format!(
            "{name} must contain between 1 and {MAX_ROM_BYTES} bytes"
        ));
    }
    let data = read_file(file).await?;
    if data.is_empty() || data.len() as u64 > MAX_ROM_BYTES {
        return Err(format!(
            "{name} must contain between 1 and {MAX_ROM_BYTES} bytes"
        ));
    }
    Ok(Some(Arc::from(data)))
}

/// Load a song and its optional PDX or chip ROMs.
///
/// MDX is identified by its extension and resolves the named PDX from the
/// dropped files. Supplied ROMs are validated and retained for VGM.
pub(super) async fn read_song(
    file: &File,
    pdx_files: &[File],
    ym2608_rom_file: Option<&File>,
    ymf278b_rom_file: Option<&File>,
) -> Result<Arc<LoadedSong>, String> {
    let bytes = read_file(file).await?;
    let is_mdx = file
        .name()
        .rsplit('.')
        .next()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mdx"));
    let data: Arc<[u8]> = if is_mdx {
        bytes.into()
    } else {
        load_song(&bytes)?
    };
    let (format, pdx) = if is_mdx {
        let pdx = if let Some(name) = mdx_document(&data)?.header.pdx_name {
            let names: Vec<_> = pdx_files.iter().map(File::name).collect();
            let index = find_pdx(&name, &names)?;
            Some(Arc::from(read_file(&pdx_files[index]).await?))
        } else {
            None
        };
        (SongFormat::Mdx, pdx)
    } else {
        (SongFormat::detect(&data)?, None)
    };
    let (ym2608_rom, ymf278b_rom) = if format == SongFormat::Vgm {
        (
            read_rom(ym2608_rom_file, YM2608_ROM_NAME).await?,
            read_rom(ymf278b_rom_file, YMF278B_ROM_NAME).await?,
        )
    } else {
        (None, None)
    };
    Ok(Arc::new(LoadedSong {
        data,
        pdx,
        ym2608_rom,
        ymf278b_rom,
        format,
    }))
}
