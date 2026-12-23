//! Turns the raw tracks of a meeting into the final audio files, after a
//! normal stop or after a crash.
//!
//! 1. Scan the WAV segments in `.checkpoints/` ([`scan_raw_tracks`]): repair
//!    headers that lag their data (crash between data and header write),
//!    salvage whole samples from truncated segments and skip unreadable ones.
//! 2. Encode `microphone.m4a`, `system.m4a` and the mixed `audio.mp4`, all on
//!    the shared recording clock (a track's offset becomes leading silence).
//! 3. Decode each file and require at most [`MAX_DURATION_DEVIATION`] from the
//!    recorded length.
//! 4. Delete the raw tracks only when the status is [`AudioSaveStatus::Ok`].
//!    Anything else keeps them: "Lyden kunne ikke samles. Originalen er gemt."

#![deny(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashSet;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::encode::encode_pcm_s16;
use super::recording_writer::{read_manifest, TrackManifest};
use super::track_writer::{
    inspect_wav, read_wav_samples, update_wav_sizes, TrackKind, SEGMENT_LENGTH,
};

/// Raw tracks live here inside the meeting folder (the name predates the
/// WAV writer; the frontend's recovery looks for it).
pub const RAW_DIR: &str = ".checkpoints";
pub const MIXED_FILE: &str = "audio.mp4";
/// Written into the raw folder after verification.
pub const VERIFIED_MARKER: &str = "verified.json";
/// Largest allowed difference between a final file and its recorded length.
pub const MAX_DURATION_DEVIATION: f64 = 1.0;

pub const KEPT_MESSAGE: &str = "Lyden kunne ikke samles. Originalen er gemt.";

/// File name of an encoded track: `microphone.m4a`.
pub fn track_file_name(kind: TrackKind) -> String {
    format!("{}.m4a", kind.file_stem())
}

/// Outcome of saving a recording, shown to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioSaveStatus {
    /// Everything recorded is in the final files; the raw tracks are deleted.
    #[serde(rename = "ok")]
    Ok,
    /// The final files hold what could be read; some audio is missing. The
    /// raw tracks are kept.
    #[serde(rename = "delvis")]
    Partial,
    /// No usable final file; the raw tracks are kept.
    #[serde(rename = "fejlet")]
    Failed,
}

impl AudioSaveStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            AudioSaveStatus::Ok => "ok",
            AudioSaveStatus::Partial => "delvis",
            AudioSaveStatus::Failed => "fejlet",
        }
    }
}

/// Where a track's samples come from, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    File { path: PathBuf, samples: u64 },
    Silence(u64),
}

impl Source {
    fn len(&self) -> u64 {
        match self {
            Source::File { samples, .. } => *samples,
            Source::Silence(n) => *n,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScannedTrack {
    pub kind: TrackKind,
    pub offset_samples: u64,
    pub sources: Vec<Source>,
    pub segment_count: usize,
}

impl ScannedTrack {
    /// Samples of the track itself (without the offset).
    pub fn samples(&self) -> u64 {
        self.sources.iter().map(Source::len).sum()
    }

    pub fn end(&self) -> u64 {
        self.offset_samples + self.samples()
    }

    fn audio_samples(&self) -> u64 {
        self.sources
            .iter()
            .map(|s| match s {
                Source::File { samples, .. } => *samples,
                Source::Silence(_) => 0,
            })
            .sum()
    }
}

#[derive(Debug, Clone)]
pub struct ScannedTracks {
    pub sample_rate: u32,
    pub tracks: Vec<ScannedTrack>,
    /// Missing, unreadable or truncated pieces (Danish, for the message).
    pub problems: Vec<String>,
    /// The writer finished normally (stop, not a crash).
    pub complete: bool,
}

impl ScannedTracks {
    pub fn end(&self) -> u64 {
        self.tracks.iter().map(ScannedTrack::end).max().unwrap_or(0)
    }

    pub fn duration_seconds(&self) -> f64 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        self.end() as f64 / self.sample_rate as f64
    }

    pub fn segment_count(&self) -> usize {
        self.tracks.iter().map(|t| t.segment_count).sum()
    }

    pub fn has_audio(&self) -> bool {
        self.tracks.iter().any(|t| t.audio_samples() > 0)
    }
}

/// `true` if the raw folder holds WAV segments from the track writer.
pub fn has_raw_tracks(raw_dir: &Path) -> bool {
    list_segments(raw_dir)
        .map(|s| !s.is_empty())
        .unwrap_or(false)
}

/// `(kind, index, path)` of every `microphone_NNN.wav` / `system_NNN.wav`.
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
fn list_segments(raw_dir: &Path) -> io::Result<Vec<(TrackKind, u32, PathBuf)>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(raw_dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        for kind in TrackKind::ALL {
            let prefix = format!("{}_", kind.file_stem());
            if let Some(index) = name
                .strip_prefix(&prefix)
                .and_then(|rest| rest.strip_suffix(".wav"))
                .and_then(|n| n.parse::<u32>().ok())
            {
                found.push((kind, index, entry.path()));
            }
        }
    }
    found.sort_by_key(|a| (a.0, a.1));
    Ok(found)
}

/// Read what is on disk. With `repair`, headers that lag their data are
/// rewritten so the files play in any player.
pub fn scan_raw_tracks(raw_dir: &Path, repair: bool) -> io::Result<ScannedTracks> {
    let mut problems = Vec::new();
    let manifest = match read_manifest(raw_dir) {
        Ok(m) => Some(m),
        Err(e) => {
            log::warn!("No usable tracks.json in {}: {e}", raw_dir.display());
            None
        }
    };
    let segments = list_segments(raw_dir)?;
    if let Some(dropped) = manifest
        .as_ref()
        .map(|m| m.dropped_samples)
        .filter(|&n| n > 0)
    {
        problems.push(format!("{dropped} lydsamples blev tabt i optagelseskøen"));
    }
    let mut sample_rate = manifest.as_ref().map(|m| m.sample_rate).filter(|&r| r > 0);
    let mut tracks = Vec::new();

    for kind in TrackKind::ALL {
        let files: Vec<_> = segments.iter().filter(|s| s.0 == kind).collect();
        if files.is_empty() {
            if manifest.as_ref().is_some_and(|m| {
                m.tracks.iter().any(|t| {
                    t.kind == kind
                        && (!t.segments.is_empty()
                            || t.recorded_samples.unwrap_or(0) > 0
                            || t.lost_samples > 0)
                })
            }) {
                problems.push(format!("{}-sporet mangler", danish_track_name(kind)));
            }
            continue;
        }
        let mut sources = Vec::new();
        let mut expected_index = 0u32;
        for (position, (_, index, path)) in files.iter().enumerate() {
            let is_last = position + 1 == files.len();
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            while expected_index < *index {
                problems.push(format!(
                    "{} mangler",
                    super::track_writer::segment_file_name(kind, expected_index)
                ));
                sources.push(Source::Silence(segment_samples(sample_rate)));
                expected_index += 1;
            }
            expected_index = index + 1;
            match inspect_wav(path) {
                Err(e) => {
                    log::warn!("Skipping unreadable segment {}: {e}", path.display());
                    problems.push(format!("{name} er ødelagt"));
                    if !is_last {
                        // Keep the later segments in place on the time axis.
                        sources.push(Source::Silence(segment_samples(sample_rate)));
                    }
                }
                Ok(wav) => {
                    if sample_rate.is_none() {
                        sample_rate = Some(wav.sample_rate);
                    }
                    if wav.truncated() {
                        log::warn!(
                            "Segment {} is truncated: header says {} bytes, file holds {}",
                            path.display(),
                            wav.header_data_bytes,
                            wav.actual_data_bytes
                        );
                        problems.push(format!("{name} er afkortet"));
                    }
                    // A truncated header is left as it is: shrinking it would
                    // hide the loss from the next scan (and turn `delvis`
                    // into `ok`). The reader stops at the real data.
                    if repair && wav.header_lags() {
                        if let Err(e) = repair_header(path, wav.actual_data_bytes) {
                            log::warn!("Could not repair the header of {}: {e}", path.display());
                        } else {
                            log::info!(
                                "Repaired header of {} ({} samples)",
                                path.display(),
                                wav.samples()
                            );
                        }
                    }
                    sources.push(Source::File {
                        path: (*path).clone(),
                        samples: wav.samples(),
                    });
                }
            }
        }
        let entry = manifest
            .as_ref()
            .and_then(|m| m.tracks.iter().find(|t| t.kind == kind));
        if manifest.is_some() && entry.is_none() {
            log::warn!(
                "{} track is not in tracks.json; assuming offset 0",
                kind.file_stem()
            );
        }
        let track = ScannedTrack {
            kind,
            offset_samples: entry.map_or(0, |t| t.offset_samples),
            sources,
            segment_count: files.len(),
        };
        if let Some(recorded) = entry.and_then(|t| t.recorded_samples) {
            if track.samples() < recorded {
                problems.push(format!(
                    "{}-sporet mangler {:.1} s",
                    danish_track_name(kind),
                    (recorded - track.samples()) as f64 / sample_rate.unwrap_or(48000) as f64
                ));
            }
        }
        if let Some(lost) = entry.map(|t| t.lost_samples).filter(|&l| l > 0) {
            problems.push(format!(
                "{:.1} s af {}-sporet nåede aldrig disken",
                lost as f64 / sample_rate.unwrap_or(48000) as f64,
                danish_track_name(kind)
            ));
        }
        tracks.push(track);
    }

    // After a crash the tracks end where each was last committed; pad them
    // to a common end like the writer does at stop.
    let end = tracks.iter().map(ScannedTrack::end).max().unwrap_or(0);
    for track in &mut tracks {
        let pad = end - track.end();
        if pad > 0 {
            track.sources.push(Source::Silence(pad));
        }
    }

    Ok(ScannedTracks {
        sample_rate: sample_rate.unwrap_or(48000),
        tracks,
        problems,
        complete: manifest.is_some_and(|m: TrackManifest| m.complete),
    })
}

fn danish_track_name(kind: TrackKind) -> &'static str {
    match kind {
        TrackKind::Microphone => "mikrofon",
        TrackKind::System => "system",
    }
}

fn segment_samples(sample_rate: Option<u32>) -> u64 {
    (SEGMENT_LENGTH.as_secs_f64() * sample_rate.unwrap_or(48000) as f64) as u64
}

#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
fn repair_header(path: &Path, data_bytes: u64) -> io::Result<()> {
    let mut file = std::fs::OpenOptions::new().write(true).open(path)?;
    update_wav_sizes(&mut file, data_bytes)?;
    file.sync_data()
}

/// Reads a list of sources as one stream of samples.
pub struct SourceReader {
    sources: Vec<Source>,
    index: usize,
    position: u64,
    file: Option<File>,
    scratch: Vec<i16>,
}

impl SourceReader {
    pub fn new(sources: Vec<Source>) -> Self {
        Self {
            sources,
            index: 0,
            position: 0,
            file: None,
            scratch: Vec::new(),
        }
    }

    /// Fill `out` with up to `max` samples; `Ok(false)` at the end.
    #[allow(clippy::disallowed_methods)] // Synchronous disk worker.
    pub fn read_block(&mut self, out: &mut Vec<i16>, max: usize) -> io::Result<bool> {
        out.clear();
        while out.len() < max {
            let Some(source) = self.sources.get(self.index) else {
                break;
            };
            let remaining = source.len() - self.position;
            if remaining == 0 {
                self.index += 1;
                self.position = 0;
                self.file = None;
                continue;
            }
            let want = ((max - out.len()) as u64).min(remaining) as usize;
            match source {
                Source::Silence(_) => {
                    out.resize(out.len() + want, 0);
                    self.position += want as u64;
                }
                Source::File { path, .. } => {
                    if self.file.is_none() {
                        self.file = Some(File::open(path)?);
                    }
                    let Some(file) = self.file.as_mut() else {
                        break;
                    };
                    let got = read_wav_samples(file, self.position, want, &mut self.scratch)?;
                    if got == 0 {
                        // The file shrank since the scan: treat the rest as silence.
                        out.resize(out.len() + want, 0);
                        self.position += want as u64;
                    } else {
                        out.extend_from_slice(&self.scratch[..got]);
                        self.position += got as u64;
                    }
                }
            }
        }
        Ok(!out.is_empty())
    }
}

/// Track sources on the shared clock: offset as leading silence.
fn timeline_sources(track: &ScannedTrack) -> Vec<Source> {
    let mut sources = Vec::with_capacity(track.sources.len() + 1);
    if track.offset_samples > 0 {
        sources.push(Source::Silence(track.offset_samples));
    }
    sources.extend(track.sources.iter().cloned());
    sources
}

/// Equal-gain headroom when both tracks are active.
pub fn mix_samples(a: i16, b: i16) -> i16 {
    ((a as i32 + b as i32) / 2) as i16
}

const BLOCK: usize = 48_000;

fn encode_track(
    ffmpeg: &Path,
    sample_rate: u32,
    track: &ScannedTrack,
    output: &Path,
) -> anyhow::Result<()> {
    let mut reader = SourceReader::new(timeline_sources(track));
    encode_pcm_s16(ffmpeg, sample_rate, "96k", output, |block| {
        reader.read_block(block, BLOCK)
    })
}

/// A block counts as speech when its RMS (mean removed, so a DC offset does
/// not count) is above about -60 dBFS. A microphone's noise floor is well
/// below that, and unlike an exact-zero test it also holds for a system track
/// that never goes digitally silent.
const ACTIVITY_MEAN_SQUARE: i128 = 1_074;
/// How long a track keeps counting as active after its last speech block
/// (blocks are 10 ms): pauses between sentences do not change the mix.
const HOLD_BLOCKS: u32 = 400;
/// The slowest move of the weight when one track goes quiet: 0.5 per second.
const RELEASE_STEP: f64 = 0.5 / 100.0;

fn block_is_active(block: &[i16]) -> bool {
    let n = block.len() as i128;
    let (sum, squares) = block.iter().fold((0i64, 0u64), |(sum, squares), &s| {
        (sum + s as i64, squares + (s as i64 * s as i64) as u64)
    });
    // n * n * variance, in integers: the same answer on every platform.
    n * squares as i128 - (sum as i128).pow(2) > ACTIVITY_MEAN_SQUARE * n * n
}

/// How the two tracks share the mix. The output is always
/// `weight * first + (1 - weight) * second` with the weight in 0..=1, so a
/// sample can never exceed the larger input and the mix cannot clip.
///
/// - Both tracks active (speech within the hold): half each.
/// - Only one active: that track at unity and the quiet one (noise floor
///   only) dropped, so solo speech keeps its level.
/// - Neither active: the weight stays where it was.
///
/// The weight moves at once when a track starts to speak (so its first
/// syllable is not faded in and the other track makes room before it) but
/// only slowly when a partner has been quiet for the whole hold, so the level
/// does not jump at pauses.
struct MixGain {
    tracks: usize,
    hold: [u32; 2],
    weight: Option<f64>,
}

impl MixGain {
    fn new(tracks: usize) -> Self {
        Self {
            tracks,
            hold: [0; 2],
            weight: None,
        }
    }

    /// Feed the next block, in order. Returns the weight of the first track
    /// at the start of that block.
    fn advance(&mut self, a: &[i16], b: &[i16]) -> f64 {
        if self.tracks < 2 {
            return 1.0;
        }
        let was = [self.hold[0] > 0, self.hold[1] > 0];
        for (hold, block) in self.hold.iter_mut().zip([a, b]) {
            *hold = if block_is_active(block) {
                HOLD_BLOCKS
            } else {
                hold.saturating_sub(1)
            };
        }
        // `slow`: the track that gains weight was already active and its
        // partner has just gone quiet.
        let (target, slow) = match [self.hold[0] > 0, self.hold[1] > 0] {
            [true, true] => (0.5, false),
            [true, false] => (1.0, was[0]),
            [false, true] => (0.0, was[1]),
            [false, false] => (self.weight.unwrap_or(0.5), false),
        };
        let weight = match self.weight {
            Some(current) if slow => {
                current + (target - current).clamp(-RELEASE_STEP, RELEASE_STEP)
            }
            _ => target,
        };
        self.weight = Some(weight);
        weight
    }
}

/// Mix one block, moving the weight linearly from `start` to `end`.
fn mix_block(a: &mut [i16], b: &[i16], start: f64, end: f64) {
    let len = a.len().max(1) as f64;
    for (i, (a, &b)) in a.iter_mut().zip(b).enumerate() {
        let weight = if start == end {
            start
        } else {
            start + (end - start) * i as f64 / len
        };
        *a = if weight == 0.5 {
            mix_samples(*a, b)
        } else {
            (*a as f64 * weight + b as f64 * (1.0 - weight)).round() as i16
        };
    }
}

/// Mixes the two tracks block by block. The next block is read ahead so the
/// weight is already in place when a track starts to speak.
struct BlockMixer {
    gain: MixGain,
    parts: [Vec<i16>; 2],
    start: f64,
}

impl BlockMixer {
    fn new(tracks: usize, first: [Vec<i16>; 2]) -> Self {
        let mut gain = MixGain::new(tracks);
        let start = gain.advance(&first[0], &first[1]);
        Self {
            gain,
            parts: first,
            start,
        }
    }

    fn is_done(&self) -> bool {
        self.parts[0].is_empty()
    }

    /// The mixed current block; `next` becomes the current block.
    fn mix_next(&mut self, next: [Vec<i16>; 2]) -> Vec<i16> {
        let end = self.gain.advance(&next[0], &next[1]);
        let [mut a, b] = std::mem::replace(&mut self.parts, next);
        mix_block(&mut a, &b, self.start, end);
        self.start = end;
        a
    }
}

fn read_mix_block(readers: &mut [SourceReader], size: usize) -> io::Result<[Vec<i16>; 2]> {
    if readers.len() > 2 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("a mix takes at most two tracks, got {}", readers.len()),
        ));
    }
    let mut parts = [Vec::new(), Vec::new()];
    for (reader, part) in readers.iter_mut().zip(&mut parts) {
        reader.read_block(part, size)?;
    }
    let len = parts[0].len().max(parts[1].len());
    for part in &mut parts {
        part.resize(len, 0);
    }
    Ok(parts)
}

fn encode_mix(ffmpeg: &Path, scanned: &ScannedTracks, output: &Path) -> anyhow::Result<()> {
    let mut readers: Vec<SourceReader> = scanned
        .tracks
        .iter()
        .map(|t| SourceReader::new(timeline_sources(t)))
        .collect();
    let size = (scanned.sample_rate as usize / 100).max(1);
    let mut mixer = BlockMixer::new(readers.len(), read_mix_block(&mut readers, size)?);
    encode_pcm_s16(ffmpeg, scanned.sample_rate, "128k", output, |block| {
        if mixer.is_done() {
            block.clear();
            return Ok(false);
        }
        *block = mixer.mix_next(read_mix_block(&mut readers, size)?);
        Ok(true)
    })
}

/// Length of an audio file found by decoding all of it (the container's own
/// duration is not trusted: with `+faststart` it is written before the data).
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
pub fn decoded_duration_seconds(path: &Path) -> anyhow::Result<f64> {
    use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
    use symphonia::core::errors::Error as SymphoniaError;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;

    let file = File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| anyhow::anyhow!("cannot read {}: {e}", path.display()))?;
    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| anyhow::anyhow!("no audio track in {}", path.display()))?;
    let track_id = track.id;
    let declared_frames = track.codec_params.n_frames;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| anyhow::anyhow!("no decoder for {}: {e}", path.display()))?;
    let mut frames = 0u64;
    let mut rate = track.codec_params.sample_rate.unwrap_or(0);
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(anyhow::anyhow!("reading {} failed: {e}", path.display())),
        };
        if packet.track_id() != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(decoded) => {
                frames += decoded.frames() as u64;
                rate = decoded.spec().rate;
            }
            Err(e) => return Err(anyhow::anyhow!("decoding {} failed: {e}", path.display())),
        }
    }
    if rate == 0 || frames == 0 {
        return Err(anyhow::anyhow!("no decoded audio in {}", path.display()));
    }
    // EOF can mean either the end of the stream or truncated packet data.
    if declared_frames.is_some_and(|declared| declared > frames) {
        return Err(anyhow::anyhow!("truncated audio in {}", path.display()));
    }
    Ok(frames as f64 / rate as f64)
}

/// Result of [`finalize_raw_tracks`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinalizeOutcome {
    pub status: AudioSaveStatus,
    /// Danish message for the user.
    pub message: String,
    pub audio_file: Option<PathBuf>,
    pub track_files: Vec<PathBuf>,
    pub duration_seconds: f64,
    pub segment_count: usize,
    pub raw_kept: bool,
    pub problems: Vec<String>,
}

impl FinalizeOutcome {
    fn failed(message: String, scanned: Option<&ScannedTracks>) -> Self {
        Self {
            status: AudioSaveStatus::Failed,
            message,
            audio_file: None,
            track_files: Vec::new(),
            duration_seconds: scanned.map_or(0.0, |s| s.duration_seconds()),
            segment_count: scanned.map_or(0, |s| s.segment_count()),
            raw_kept: true,
            problems: scanned.map(|s| s.problems.clone()).unwrap_or_default(),
        }
    }
}

/// Folders being finalized right now (stop in the background and recovery
/// must not encode the same folder twice).
static IN_PROGRESS: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

/// Is a meeting's audio being encoded right now?
pub fn is_finalizing() -> bool {
    IN_PROGRESS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|set| !set.is_empty())
}

pub(super) struct FolderGuard {
    folder: PathBuf,
    _raw_lock: Option<super::recording_writer::RawFolderLock>,
}

/// Why a folder could not be claimed for finalizing.
#[derive(Debug)]
pub(super) enum FolderError {
    /// This process is already finalizing the folder.
    InProgress,
    /// A recording or another process holds the raw folder lock.
    Locked,
    /// The folder or its lock could not be read (the audio is left untouched).
    Unavailable,
}

impl std::fmt::Display for FolderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InProgress => "Lyden samles allerede.",
            Self::Locked => "Lyden optages eller samles allerede. Prøv igen om lidt.",
            Self::Unavailable => "Mødets lydmappe kunne ikke læses. Lyden er ikke rørt.",
        })
    }
}

impl std::error::Error for FolderError {}

impl FolderGuard {
    pub(super) fn acquire(folder: &Path) -> Result<Self, FolderError> {
        let folder = folder.canonicalize().map_err(|error| {
            log::error!("Cannot resolve {}: {error}", folder.display());
            FolderError::Unavailable
        })?;
        // Claim the folder in this process first: a second finalize of the same
        // folder is refused at once instead of waiting for the file lock.
        {
            let mut guard = IN_PROGRESS.lock().unwrap_or_else(|e| e.into_inner());
            if !guard
                .get_or_insert_with(HashSet::new)
                .insert(folder.clone())
            {
                return Err(FolderError::InProgress);
            }
        }
        // From here the guard releases the claim on every early return.
        let mut claimed = Self {
            folder,
            _raw_lock: None,
        };
        let raw = claimed.folder.join(RAW_DIR);
        if raw.is_dir() {
            // Waits briefly: a status check holding the lock for a moment must
            // not make the audio fail to save.
            let lock = super::recording_writer::lock_raw_folder(&raw).map_err(|error| {
                log::warn!("Cannot lock {}: {error:?}", raw.display());
                match error {
                    super::recording_writer::LockError::Held => FolderError::Locked,
                    super::recording_writer::LockError::Io(_) => FolderError::Unavailable,
                }
            })?;
            claimed._raw_lock = Some(lock);
        }
        Ok(claimed)
    }
}

impl Drop for FolderGuard {
    fn drop(&mut self) {
        let mut guard = IN_PROGRESS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(set) = guard.as_mut() {
            set.remove(&self.folder);
        }
    }
}

/// Encode, verify and (only on `Ok`) delete the raw tracks of a meeting
/// folder. Blocking; run it on a blocking thread. `ffmpeg` is the encoder to
/// use (`None`: not found).
pub fn finalize_raw_tracks(meeting_folder: &Path, ffmpeg: Option<&Path>) -> FinalizeOutcome {
    finalize_tracks(meeting_folder, ffmpeg, false)
}

/// [`finalize_raw_tracks`] for a recording that has just been handed to this
/// app. After a restart the startup pass may be encoding the same folder, or
/// have finished it: wait for it and report its result.
pub fn finalize_after_stop(meeting_folder: &Path, ffmpeg: Option<&Path>) -> FinalizeOutcome {
    loop {
        while in_progress(meeting_folder) {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if let Some(outcome) = finished_outcome(meeting_folder) {
            return outcome;
        }
        let outcome = finalize_raw_tracks(meeting_folder, ffmpeg);
        // The startup pass claimed the folder between the check and the call.
        if outcome.status == AudioSaveStatus::Failed && in_progress(meeting_folder) {
            continue;
        }
        return outcome;
    }
}

#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
fn in_progress(folder: &Path) -> bool {
    let Ok(folder) = folder.canonicalize() else {
        return false;
    };
    IN_PROGRESS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|set| set.contains(&folder))
}

/// The final audio exists: the raw tracks are deleted after an `ok`, and
/// marked after a partial result.
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
fn finished_outcome(folder: &Path) -> Option<FinalizeOutcome> {
    let mixed = folder.join(MIXED_FILE);
    if !mixed.is_file() {
        return None;
    }
    let raw = folder.join(RAW_DIR);
    if has_raw_tracks(&raw) {
        let text = std::fs::read_to_string(raw.join(VERIFIED_MARKER)).ok()?;
        return serde_json::from_str::<FinalizeOutcome>(&text)
            .ok()
            .filter(|outcome| outcome.status != AudioSaveStatus::Failed);
    }
    Some(FinalizeOutcome {
        status: AudioSaveStatus::Ok,
        message: "Lyden er gemt.".to_string(),
        audio_file: Some(mixed.clone()),
        track_files: [TrackKind::Microphone, TrackKind::System]
            .map(|kind| folder.join(track_file_name(kind)))
            .into_iter()
            .filter(|file| file.is_file())
            .collect(),
        duration_seconds: decoded_duration_seconds(&mixed).unwrap_or(0.0),
        segment_count: 0,
        raw_kept: false,
        problems: Vec::new(),
    })
}

/// Recovery keeps its inputs until the meeting has been saved to the database.
pub fn recover_raw_tracks(meeting_folder: &Path, ffmpeg: Option<&Path>) -> FinalizeOutcome {
    finalize_tracks(meeting_folder, ffmpeg, true)
}

#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
fn finalize_tracks(
    meeting_folder: &Path,
    ffmpeg: Option<&Path>,
    keep_raw: bool,
) -> FinalizeOutcome {
    let _guard = match FolderGuard::acquire(meeting_folder) {
        Ok(guard) => guard,
        Err(error) => return FinalizeOutcome::failed(error.to_string(), None),
    };
    let raw_dir = meeting_folder.join(RAW_DIR);
    match std::fs::remove_file(raw_dir.join(VERIFIED_MARKER)) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return FinalizeOutcome::failed(format!("{KEPT_MESSAGE} ({e})"), None),
    }
    let started = std::time::Instant::now();
    let scanned = match scan_raw_tracks(&raw_dir, true) {
        Ok(s) => s,
        Err(e) => {
            log::error!("Cannot read the raw tracks in {}: {e}", raw_dir.display());
            return FinalizeOutcome::failed(format!("{KEPT_MESSAGE} ({e})"), None);
        }
    };
    if !scanned.has_audio() {
        return FinalizeOutcome::failed("Der er ingen lyd at samle.".to_string(), Some(&scanned));
    }
    let Some(ffmpeg) = ffmpeg else {
        log::error!("FFmpeg not found; raw tracks kept in {}", raw_dir.display());
        return finish(
            &raw_dir,
            FinalizeOutcome::failed(
                format!("{KEPT_MESSAGE} FFmpeg blev ikke fundet."),
                Some(&scanned),
            ),
        );
    };

    let expected = scanned.duration_seconds();
    let mut outputs: Vec<(PathBuf, PathBuf)> = Vec::new();
    for track in &scanned.tracks {
        let file = meeting_folder.join(track_file_name(track.kind));
        outputs.push((file.clone(), temp_path(&file)));
    }
    let mixed = meeting_folder.join(MIXED_FILE);
    outputs.push((mixed.clone(), temp_path(&mixed)));

    // The outputs do not depend on each other and FFmpeg's AAC encoder uses one
    // core, so a long recording is encoded in about a third of the time when
    // they run side by side. Each one still writes its own temporary file,
    // and nothing is moved into place before every output has been verified.
    let results: Vec<anyhow::Result<()>> = std::thread::scope(|scope| {
        let handles: Vec<_> = outputs
            .iter()
            .enumerate()
            .map(|(i, (_, tmp))| {
                let scanned = &scanned;
                scope.spawn(move || match scanned.tracks.get(i) {
                    Some(track) => encode_track(ffmpeg, scanned.sample_rate, track, tmp),
                    None => encode_mix(ffmpeg, scanned, tmp),
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("The encoder thread panicked")))
            })
            .collect()
    });
    let mut encode_error = None;
    for ((_, tmp), result) in outputs.iter().zip(results) {
        if let Err(e) = result {
            log::error!("Encoding {} failed: {e:#}", tmp.display());
            encode_error.get_or_insert(format!("{e:#}"));
        }
    }
    if let Some(error) = encode_error {
        remove_temps(&outputs);
        return finish(
            &raw_dir,
            FinalizeOutcome::failed(format!("{KEPT_MESSAGE} ({error})"), Some(&scanned)),
        );
    }

    for (_, tmp) in &outputs {
        match decoded_duration_seconds(tmp) {
            Ok(actual) if (actual - expected).abs() <= MAX_DURATION_DEVIATION => {
                log::info!(
                    "Verified {}: {actual:.2}s (recorded {expected:.2}s)",
                    tmp.display()
                );
            }
            Ok(actual) => {
                log::error!(
                    "{} is {actual:.2}s but {expected:.2}s were recorded; raw tracks kept",
                    tmp.display()
                );
                remove_temps(&outputs);
                return finish(
                    &raw_dir,
                    FinalizeOutcome::failed(
                        format!("{KEPT_MESSAGE} Den samlede fil er {actual:.1} s, men der blev optaget {expected:.1} s."),
                        Some(&scanned),
                    ),
                );
            }
            Err(e) => {
                log::error!("Cannot verify {}: {e:#}", tmp.display());
                remove_temps(&outputs);
                return finish(
                    &raw_dir,
                    FinalizeOutcome::failed(format!("{KEPT_MESSAGE} ({e})"), Some(&scanned)),
                );
            }
        }
    }
    for (file, tmp) in &outputs {
        if let Err(e) = std::fs::rename(tmp, file) {
            log::error!("Cannot move {} into place: {e}", file.display());
            remove_temps(&outputs);
            return finish(
                &raw_dir,
                FinalizeOutcome::failed(format!("{KEPT_MESSAGE} ({e})"), Some(&scanned)),
            );
        }
    }

    let status = if scanned.problems.is_empty() {
        AudioSaveStatus::Ok
    } else {
        AudioSaveStatus::Partial
    };
    let message = match status {
        AudioSaveStatus::Ok => "Lyden er gemt.".to_string(),
        _ => format!(
            "Lyden er delvist gemt: {}. Originalen er gemt.",
            scanned.problems.join(", ")
        ),
    };
    log::info!(
        "Finalized {} in {:.1}s: status {}, {:.1}s of audio",
        meeting_folder.display(),
        started.elapsed().as_secs_f64(),
        status.as_str(),
        expected
    );
    let outcome = FinalizeOutcome {
        status,
        message,
        audio_file: Some(mixed),
        track_files: outputs
            .iter()
            .take(scanned.tracks.len())
            .map(|(f, _)| f.clone())
            .collect(),
        duration_seconds: expected,
        segment_count: scanned.segment_count(),
        raw_kept: true,
        problems: scanned.problems.clone(),
    };
    finish_with_cleanup(&raw_dir, outcome, !keep_raw)
}

/// Record the outcome next to the raw tracks, and delete them on `Ok`.
fn finish(raw_dir: &Path, outcome: FinalizeOutcome) -> FinalizeOutcome {
    finish_with_cleanup(raw_dir, outcome, true)
}

#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
pub(super) fn finish_with_cleanup(
    raw_dir: &Path,
    mut outcome: FinalizeOutcome,
    cleanup: bool,
) -> FinalizeOutcome {
    match serde_json::to_string_pretty(&outcome) {
        Ok(json) => {
            if let Err(e) = std::fs::write(raw_dir.join(VERIFIED_MARKER), json) {
                log::warn!("Could not write {VERIFIED_MARKER}: {e}");
            }
        }
        Err(e) => log::warn!("Could not serialize the finalize outcome: {e}"),
    }
    if outcome.status == AudioSaveStatus::Ok && cleanup {
        match std::fs::remove_dir_all(raw_dir) {
            Ok(()) => {
                outcome.raw_kept = false;
                log::info!(
                    "Raw tracks deleted after verification: {}",
                    raw_dir.display()
                );
            }
            Err(e) => log::warn!(
                "Could not delete the raw tracks in {}: {e}",
                raw_dir.display()
            ),
        }
    } else {
        log::warn!(
            "Raw tracks kept in {} (status {})",
            raw_dir.display(),
            outcome.status.as_str()
        );
    }
    if let Some(folder) = raw_dir.parent() {
        if let Err(e) = update_metadata(folder, &outcome) {
            log::warn!(
                "Could not update metadata.json in {}: {e}",
                folder.display()
            );
        }
    }
    outcome
}

/// Finalize attempts recorded in a stopped meeting's raw folder.
const ATTEMPTS_FILE: &str = "finalize_attempts";

/// Startup retries before a failing meeting is left for the user.
pub const MAX_STARTUP_ATTEMPTS: u32 = 3;

/// Meeting folders under `recordings_dir` whose recording was stopped
/// normally but whose final files were never made: the app closed during
/// the background encode, or FFmpeg failed. Crashed recordings (manifest not
/// complete) are left to the recovery dialog, and `partial` results are
/// final.
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
pub fn pending_finalize_folders(recordings_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(recordings_dir) else {
        return Vec::new();
    };
    let mut folders: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|folder| {
            let raw = folder.join(RAW_DIR);
            has_raw_tracks(&raw)
                && read_manifest(&raw).is_ok_and(|m| m.complete)
                && matches!(
                    read_verified_status(&raw),
                    None | Some(AudioSaveStatus::Failed)
                )
                && read_attempts(&raw) < MAX_STARTUP_ATTEMPTS
        })
        .collect();
    folders.sort();
    folders
}

#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
fn read_attempts(raw_dir: &Path) -> u32 {
    std::fs::read_to_string(raw_dir.join(ATTEMPTS_FILE))
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or(0)
}

/// Finalize every folder from [`pending_finalize_folders`]. Blocking; run it
/// on a blocking thread at startup, before a recording can start.
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
pub fn finalize_pending_recordings(
    recordings_dir: &Path,
    ffmpeg: Option<&Path>,
) -> Vec<(PathBuf, FinalizeOutcome)> {
    pending_finalize_folders(recordings_dir)
        .into_iter()
        .map(|folder| {
            let raw = folder.join(RAW_DIR);
            let attempts = read_attempts(&raw) + 1;
            if let Err(e) = std::fs::write(raw.join(ATTEMPTS_FILE), attempts.to_string()) {
                log::warn!(
                    "Could not record the finalize attempt in {}: {e}",
                    raw.display()
                );
            }
            log::info!(
                "Finishing the audio of {} (startup attempt {attempts})",
                folder.display()
            );
            let outcome = finalize_raw_tracks(&folder, ffmpeg);
            (folder, outcome)
        })
        .collect()
}

/// Run [`finalize_pending_recordings`] on the recordings folder. Call once at
/// app startup.
pub async fn finalize_pending_at_startup() {
    let recordings = super::recording_preferences::get_default_recordings_folder();
    let result = tokio::task::spawn_blocking(move || {
        let ffmpeg = super::ffmpeg::find_ffmpeg_path();
        let done = finalize_pending_recordings(&recordings, ffmpeg.as_deref());
        crate::recover::scan_at_startup(&recordings);
        done
    })
    .await;
    match result {
        Ok(done) => {
            for (folder, outcome) in done {
                log::info!(
                    "Startup finalize of {}: {} ({})",
                    folder.display(),
                    outcome.status.as_str(),
                    outcome.message
                );
            }
        }
        Err(e) => log::error!("Startup finalize panicked: {e}"),
    }
}

/// Status of the last finalize, read from the marker in the raw folder.
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
pub fn read_verified_status(raw_dir: &Path) -> Option<AudioSaveStatus> {
    let text = std::fs::read_to_string(raw_dir.join(VERIFIED_MARKER)).ok()?;
    serde_json::from_str::<FinalizeOutcome>(&text)
        .ok()
        .map(|o| o.status)
}

/// Recovery and database persistence are separate calls; check the files
/// again before allowing the latter to delete the originals.
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
pub fn verify_saved_outputs(raw_dir: &Path) -> anyhow::Result<()> {
    let outcome: FinalizeOutcome =
        serde_json::from_slice(&std::fs::read(raw_dir.join(VERIFIED_MARKER))?)?;
    anyhow::ensure!(outcome.status == AudioSaveStatus::Ok, "{KEPT_MESSAGE}");
    let mixed = outcome
        .audio_file
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!(KEPT_MESSAGE))?;
    for path in outcome.track_files.iter().chain(std::iter::once(mixed)) {
        let actual = decoded_duration_seconds(path)?;
        anyhow::ensure!(
            (actual - outcome.duration_seconds).abs() <= MAX_DURATION_DEVIATION,
            "{KEPT_MESSAGE}"
        );
    }
    Ok(())
}

/// Add the audio outcome to the meeting's metadata.json (if it exists).
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
fn update_metadata(folder: &Path, outcome: &FinalizeOutcome) -> io::Result<()> {
    let path = folder.join("metadata.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut value: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let Some(map) = value.as_object_mut() else {
        return Ok(());
    };
    let file_name = |p: &PathBuf| p.file_name().map(|n| n.to_string_lossy().to_string());
    map.insert("audio_status".into(), outcome.status.as_str().into());
    map.insert("audio_message".into(), outcome.message.clone().into());
    if let Some(name) = outcome.audio_file.as_ref().and_then(file_name) {
        map.insert("audio_file".into(), name.into());
    }
    let tracks: Vec<String> = outcome.track_files.iter().filter_map(file_name).collect();
    map.insert("track_files".into(), tracks.into());
    let json = serde_json::to_string_pretty(&value).map_err(io::Error::other)?;
    let tmp = folder.join(".metadata.json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, &path)
}

fn temp_path(file: &Path) -> PathBuf {
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    file.with_file_name(format!(".{name}.tmp"))
}

#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
fn remove_temps(outputs: &[(PathBuf, PathBuf)]) {
    for (_, tmp) in outputs {
        let _ = std::fs::remove_file(tmp);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::super::recording_writer::{
        spawn_writer, write_manifest, LogObserver, ManifestTrack,
    };
    use super::super::track_writer::{
        segment_file_name, write_wav_header, TrackWriter, WavSegmentStorage,
    };
    use super::*;
    use std::io::Write;
    use std::sync::Arc;

    fn ffmpeg() -> Option<PathBuf> {
        super::super::ffmpeg::find_ffmpeg_path()
    }

    /// Record `seconds` of a tone on both tracks through the real writer.
    fn record(folder: &Path, seconds: u32) {
        let raw = folder.join(RAW_DIR);
        std::fs::create_dir_all(&raw).unwrap();
        let (tx, handle) = spawn_writer(raw, 48000, Arc::new(LogObserver)).unwrap();
        for i in 0..seconds * 100 {
            let end = (i + 1) as f64 * 0.01;
            let tone: Vec<f32> = (0..480)
                .map(|n| ((i * 480 + n) as f32 * 0.05).sin() * 0.3)
                .collect();
            tx.send(TrackKind::Microphone, tone.clone(), Some(end))
                .unwrap();
            tx.send(TrackKind::System, tone, Some(end)).unwrap();
        }
        drop(tx);
        handle.join().unwrap();
    }

    #[test]
    fn folder_guard_waits_out_a_status_check_holding_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join(RAW_DIR);
        std::fs::create_dir_all(&raw).unwrap();
        let check = super::super::recording_writer::tests::hold_lock(
            &raw,
            std::time::Duration::from_millis(300),
        );
        let started = std::time::Instant::now();
        let guard = FolderGuard::acquire(dir.path()).unwrap();
        assert!(started.elapsed() >= std::time::Duration::from_millis(200));
        drop(guard);
        check.join().unwrap();
    }

    #[test]
    fn folder_guard_tells_a_held_lock_from_an_unreadable_folder() {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join(RAW_DIR);
        std::fs::create_dir_all(&raw).unwrap();
        let writer = super::super::recording_writer::lock_raw_folder(&raw).unwrap();
        let error = FolderGuard::acquire(dir.path()).err().unwrap();
        assert!(matches!(error, FolderError::Locked));
        assert_eq!(
            error.to_string(),
            "Lyden optages eller samles allerede. Prøv igen om lidt."
        );
        let outcome = finalize_raw_tracks(dir.path(), None);
        assert_eq!(outcome.status, AudioSaveStatus::Failed);
        assert_eq!(outcome.message, error.to_string());
        drop(writer);
        // The refused attempts released their claim on the folder.
        drop(FolderGuard::acquire(dir.path()).unwrap());

        let error = FolderGuard::acquire(&dir.path().join("missing"))
            .err()
            .unwrap();
        assert!(matches!(error, FolderError::Unavailable));
        assert_eq!(
            error.to_string(),
            "Mødets lydmappe kunne ikke læses. Lyden er ikke rørt."
        );
    }

    #[test]
    fn a_folder_being_finalized_counts_as_finalizing() {
        let dir = tempfile::tempdir().unwrap();
        let guard = FolderGuard::acquire(dir.path()).unwrap();
        assert!(is_finalizing());
        drop(guard);
    }

    /// After a restart the startup pass and the hand-over of the recording
    /// both want to encode the folder: one does, and both report its result.
    #[test]
    fn a_handed_over_recording_waits_for_the_startup_pass() {
        let ffmpeg = ffmpeg().expect("ffmpeg");
        let dir = tempfile::tempdir().unwrap();
        record(dir.path(), 2);
        let claimed = FolderGuard::acquire(dir.path()).unwrap();
        let waiting = {
            let (folder, ffmpeg) = (dir.path().to_path_buf(), ffmpeg.clone());
            std::thread::spawn(move || finalize_after_stop(&folder, Some(&ffmpeg)))
        };
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!waiting.is_finished());
        drop(claimed);
        assert_eq!(waiting.join().unwrap().status, AudioSaveStatus::Ok);
        assert!(!dir.path().join(RAW_DIR).exists());

        // Encoded and tidied up already: the same answer, not a failure.
        let again = finalize_after_stop(dir.path(), Some(&ffmpeg));
        assert_eq!(again.status, AudioSaveStatus::Ok);
        assert_eq!(again.audio_file, Some(dir.path().join(MIXED_FILE)));
        assert_eq!(again.track_files.len(), 2);
        assert!((again.duration_seconds - 2.0).abs() < 0.2);
    }

    #[test]
    fn missing_entire_track_remains_partial() {
        let dir = tempfile::tempdir().unwrap();
        record(dir.path(), 1);
        let raw = dir.path().join(RAW_DIR);
        std::fs::remove_file(raw.join("system_000.wav")).unwrap();
        let scanned = scan_raw_tracks(&raw, false).unwrap();
        assert!(!scanned.problems.is_empty());
        let Some(ffmpeg) = ffmpeg() else { return };
        let outcome = finalize_raw_tracks(dir.path(), Some(&ffmpeg));
        assert_eq!(outcome.status, AudioSaveStatus::Partial);
        assert!(outcome.raw_kept);
        assert!(raw.exists());
    }

    #[test]
    fn persisted_losses_remain_partial_after_repeated_finalize() {
        let dir = tempfile::tempdir().unwrap();
        record(dir.path(), 1);
        let raw = dir.path().join(RAW_DIR);
        let mut manifest = read_manifest(&raw).unwrap();
        manifest.dropped_samples = 200;
        manifest.tracks[0].lost_samples = 100;
        write_manifest(&raw, &manifest).unwrap();
        let scanned = scan_raw_tracks(&raw, false).unwrap();
        assert_eq!(scanned.problems.len(), 2);
        let Some(ffmpeg) = ffmpeg() else { return };
        for _ in 0..2 {
            let outcome = finalize_raw_tracks(dir.path(), Some(&ffmpeg));
            assert_eq!(
                outcome.status,
                AudioSaveStatus::Partial,
                "{}",
                outcome.message
            );
            assert!(outcome.raw_kept);
            assert!(raw.exists());
            assert_eq!(outcome.problems.len(), 2);
        }
    }

    #[test]
    fn mixed_wav_timeline_preserves_solo_level_across_gaps() {
        let ffmpeg = ffmpeg().expect("ffmpeg is required for the mix regression");
        let dir = tempfile::tempdir().unwrap();
        let rate = 48_000usize;
        let tone: Vec<i16> = (0..16 * rate)
            .map(|i| {
                (28_000.0 * (std::f64::consts::TAU * 440.0 * i as f64 / rate as f64).sin()).round()
                    as i16
            })
            .collect();
        let continuous = dir.path().join("continuous.wav");
        let interrupted = dir.path().join("interrupted.wav");
        write_segment(&continuous, &tone, tone.len() as u64);
        // Speaks 0.25-1.0 s and 8.0-8.75 s, with seven digitally silent seconds
        // in between (longer than the hold plus the release).
        let mut other = tone[rate / 4..rate].to_vec();
        other.extend(vec![0; 7 * rate]);
        other.extend_from_slice(&tone[8 * rate..8 * rate + 3 * rate / 4]);
        write_segment(&interrupted, &other, other.len() as u64);
        let originals = [
            std::fs::read(&continuous).unwrap(),
            std::fs::read(&interrupted).unwrap(),
        ];
        // Exercise both microphone/system roles, including exhaustion of either reader.
        for reverse in [false, true] {
            let mut tracks = vec![
                ScannedTrack {
                    kind: TrackKind::Microphone,
                    offset_samples: 0,
                    sources: vec![Source::File {
                        path: continuous.clone(),
                        samples: tone.len() as u64,
                    }],
                    segment_count: 1,
                },
                ScannedTrack {
                    kind: TrackKind::System,
                    offset_samples: (rate / 4) as u64,
                    sources: vec![Source::File {
                        path: interrupted.clone(),
                        samples: other.len() as u64,
                    }],
                    segment_count: 1,
                },
            ];
            if reverse {
                // Recovery can represent the same hole as a separate silence source.
                // The tone has an integer number of periods in each piece.
                tracks[1].sources = vec![
                    Source::File {
                        path: interrupted.clone(),
                        samples: (3 * rate / 4) as u64,
                    },
                    Source::Silence(7 * rate as u64),
                    Source::File {
                        path: interrupted.clone(),
                        samples: (3 * rate / 4) as u64,
                    },
                ];
                tracks[0].kind = TrackKind::System;
                tracks[1].kind = TrackKind::Microphone;
                tracks.reverse();
            }
            let scanned = ScannedTracks {
                sample_rate: rate as u32,
                tracks,
                problems: vec![],
                complete: true,
            };
            let output = dir.path().join("mix.mp4");
            encode_mix(&ffmpeg, &scanned, &output).unwrap();
            let first = std::fs::read(&output).unwrap();
            encode_mix(&ffmpeg, &scanned, &output).unwrap();
            assert_eq!(
                first,
                std::fs::read(&output).unwrap(),
                "deterministic AAC output"
            );
            let decoded = super::super::decoder::decode_audio_file(&output).unwrap();
            assert!((decoded.duration_seconds - 16.0).abs() < 0.05);
            // Compare RMS away from AAC edges and gain transitions: no clipped
            // peaks or zero holes, unity gain during solo speech, and half gain
            // while the silent partner is still inside the 4 s hold (the
            // overlapping tones are identical, so overlap keeps the tone level).
            for (start, end, gain) in [
                (0.05, 0.20, 1.0),
                (0.35, 0.9, 1.0),
                (1.2, 1.9, 0.5),
                (3.0, 4.5, 0.5),
                (6.2, 7.8, 1.0),
                (8.1, 8.7, 1.0),
                (9.0, 12.5, 0.5),
                (14.2, 15.9, 1.0),
            ] {
                let samples =
                    &decoded.samples[(start * rate as f64) as usize..(end * rate as f64) as usize];
                let rms = (samples.iter().map(|&s| (s as f64).powi(2)).sum::<f64>()
                    / samples.len() as f64)
                    .sqrt();
                let expected = gain * 28_000.0 / 32768.0 / 2.0f64.sqrt();
                assert!(
                    (rms - expected).abs() < 0.02,
                    "{start}..{end}: rms {rms}, expected {expected}"
                );
                let longest_zero_run = samples
                    .split(|s| s.abs() > 0.0001)
                    .map(|s| s.len())
                    .max()
                    .unwrap_or(0);
                assert!(longest_zero_run <= rate / 200, "zero hole over 5 ms");
            }
        }
        let scanned = ScannedTracks {
            sample_rate: rate as u32,
            tracks: vec![ScannedTrack {
                kind: TrackKind::System,
                offset_samples: 0,
                sources: vec![Source::File {
                    path: continuous.clone(),
                    samples: tone.len() as u64,
                }],
                segment_count: 1,
            }],
            problems: vec![],
            complete: true,
        };
        let single = dir.path().join("single.mp4");
        encode_mix(&ffmpeg, &scanned, &single).unwrap();
        let decoded = super::super::decoder::decode_audio_file(&single).unwrap();
        assert_eq!(decoded.sample_rate, rate as u32);
        assert_eq!(decoded.channels, 1);
        let rms = (decoded.samples[rate..2 * rate]
            .iter()
            .map(|&s| (s as f64).powi(2))
            .sum::<f64>()
            / rate as f64)
            .sqrt();
        assert!(
            (rms - 28_000.0 / 32768.0 / 2.0f64.sqrt()).abs() < 0.02,
            "single track keeps unity gain"
        );
        let single_bytes = std::fs::read(&single).unwrap();
        let silent_file = dir.path().join("silent.wav");
        write_segment(&silent_file, &vec![0; tone.len()], tone.len() as u64);
        for silent_source in [
            Source::Silence(tone.len() as u64),
            Source::File {
                path: silent_file,
                samples: tone.len() as u64,
            },
        ] {
            for reverse in [false, true] {
                let mut tracks = scanned.tracks.clone();
                tracks.push(ScannedTrack {
                    kind: TrackKind::Microphone,
                    offset_samples: 0,
                    sources: vec![silent_source.clone()],
                    segment_count: 1,
                });
                if reverse {
                    tracks.reverse();
                }
                let with_silence = ScannedTracks {
                    sample_rate: scanned.sample_rate,
                    tracks,
                    problems: vec![],
                    complete: true,
                };
                encode_mix(
                    &ffmpeg,
                    &with_silence,
                    &dir.path().join("silent-partner.mp4"),
                )
                .unwrap();
                assert_eq!(
                    single_bytes,
                    std::fs::read(dir.path().join("silent-partner.mp4")).unwrap(),
                    "a silent partner must not change encoded solo level or bytes"
                );
            }
        }
        assert_eq!(originals[0], std::fs::read(continuous).unwrap());
        assert_eq!(originals[1], std::fs::read(interrupted).unwrap());
    }

    /// Adds a sine to `track` between `from` and `to` seconds.
    fn add_tone(track: &mut [i16], rate: usize, freq: f64, amplitude: f64, from: f64, to: f64) {
        for i in (from * rate as f64) as usize..(to * rate as f64) as usize {
            let s = amplitude * (std::f64::consts::TAU * freq * i as f64 / rate as f64).sin();
            track[i] = track[i].saturating_add(s.round() as i16);
        }
    }

    /// Deterministic noise of up to `peak` units either way plus a DC offset:
    /// a recording's noise floor.
    fn add_noise(track: &mut [i16], seed: u32, peak: i16, offset: i16) {
        let mut state = seed;
        for s in track.iter_mut() {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = ((state >> 16) % (2 * peak as u32 + 1)) as i16 - peak;
            *s = s.saturating_add(noise + offset);
        }
    }

    fn rms(samples: &[i16]) -> f64 {
        (samples.iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / samples.len() as f64).sqrt()
    }

    /// Runs two equally long tracks through the same block mixer that
    /// `encode_mix` uses.
    fn mix_pcm(a: &[i16], b: &[i16], size: usize) -> Vec<i16> {
        assert_eq!(a.len(), b.len());
        let block = |i: usize| -> [Vec<i16>; 2] {
            let range = (i * size).min(a.len())..((i + 1) * size).min(a.len());
            [a[range.clone()].to_vec(), b[range].to_vec()]
        };
        let mut mixer = BlockMixer::new(2, block(0));
        let mut out = Vec::new();
        let mut i = 1;
        while !mixer.is_done() {
            out.extend(mixer.mix_next(block(i)));
            i += 1;
        }
        assert_eq!(out.len(), a.len());
        out
    }

    #[test]
    fn activity_ignores_noise_floor_and_dc_offset() {
        let size = 480;
        let rate = 48_000;
        let mut block = vec![0i16; size];
        assert!(!block_is_active(&block), "digital silence");
        assert!(!block_is_active(&[]), "no samples");
        add_noise(&mut block, 7, 3, 0);
        assert!(!block_is_active(&block), "noise floor of a few units");
        let mut offset = vec![0i16; size];
        add_noise(&mut offset, 8, 3, 300);
        assert!(!block_is_active(&offset), "a DC offset is not speech");
        let mut faint = vec![0i16; 2 * size];
        add_tone(&mut faint, rate, 440.0, 20.0, 0.0, 0.02);
        assert!(!block_is_active(&faint[..size]), "about -67 dBFS");
        for amplitude in [200.0, 5_000.0, 32_767.0] {
            let mut speech = vec![0i16; 2 * size];
            add_tone(&mut speech, rate, 440.0, amplitude, 0.0, 0.02);
            assert!(block_is_active(&speech[..size]), "amplitude {amplitude}");
        }
    }

    #[test]
    fn mix_weight_holds_for_seconds_and_releases_slowly() {
        let size = 160;
        let loud: Vec<i16> = (0..size)
            .map(|i| if i % 2 == 0 { 5_000 } else { -5_000 })
            .collect();
        let quiet: Vec<i16> = (0..size).map(|i| if i % 2 == 0 { 2 } else { -2 }).collect();
        let zeros = vec![0i16; size];
        let mut gain = MixGain::new(2);
        let mut run = |a: &Vec<i16>, b: &Vec<i16>, blocks: usize| -> Vec<f64> {
            (0..blocks).map(|_| gain.advance(a, b)).collect()
        };

        let solo = run(&loud, &zeros, 20);
        assert!(solo.iter().all(|&w| w == 1.0), "solo speech is unity");

        // The partner starts: half each from its first block, not faded in.
        let overlap = run(&loud, &loud, 5);
        assert!(overlap.iter().all(|&w| w == 0.5), "{overlap:?}");

        // The partner goes quiet (noise floor): half gain is held for 4 s.
        let quiet_partner = run(&loud, &quiet, 600);
        assert!(
            quiet_partner[..399].iter().all(|&w| w == 0.5),
            "held through the pause"
        );
        let release = &quiet_partner[399..];
        let mut previous = 0.5;
        for &w in release {
            assert!(
                w >= previous && w - previous <= RELEASE_STEP + 1e-12,
                "release moves at most {RELEASE_STEP} per 10 ms: {previous} -> {w}"
            );
            previous = w;
        }
        let full = release.iter().position(|&w| w > 1.0 - 1e-9);
        assert!(matches!(full, Some(99 | 100)), "1 s swing: {full:?}");
        assert!(release.iter().all(|&w| w <= 1.0));
        assert_eq!(*release.last().unwrap(), 1.0);

        // The partner speaks again: half gain at once.
        assert_eq!(run(&loud, &loud, 1), [0.5]);

        // Roles swapped: the second track ends up at unity (weight 0).
        let swapped = run(&quiet, &loud, 600);
        assert!(swapped[..399].iter().all(|&w| w == 0.5));
        assert_eq!(*swapped.last().unwrap(), 0.0);

        // Nobody speaks: the weight stays; a track that starts alone is at
        // unity from its first block.
        assert!(run(&quiet, &zeros, 1_000).iter().all(|&w| w == 0.0));
        assert_eq!(run(&loud, &quiet, 1), [1.0]);
        assert_eq!(
            run(&quiet, &loud, 1),
            [0.5],
            "the first track is still held"
        );
    }

    #[test]
    fn a_single_track_always_keeps_unity() {
        let mut gain = MixGain::new(1);
        let quiet = vec![3i16; 160];
        assert_eq!(gain.advance(&quiet, &[0; 160]), 1.0);
        let mut block = quiet.clone();
        mix_block(&mut block, &[0; 160], 1.0, 1.0);
        assert_eq!(block, quiet);
    }

    #[test]
    fn mix_blocks_move_the_weight_smoothly_and_never_clip() {
        for rate in [16_000usize, 44_100, 48_000] {
            let size = rate / 100;
            let zeros = vec![0i16; size];
            let solo = vec![28_000i16; size];
            // Exactly unity for either track when the other is silent.
            let mut a = solo.clone();
            mix_block(&mut a, &zeros, 1.0, 1.0);
            assert_eq!(a, solo);
            let mut a = zeros.clone();
            mix_block(&mut a, &solo, 0.0, 0.0);
            assert_eq!(a, solo);
            // Equal samples keep their value at half each, even at full scale.
            for sample in [i16::MIN, -30_000, 30_000, i16::MAX] {
                let mut a = vec![sample; size];
                let b = a.clone();
                mix_block(&mut a, &b, 0.5, 0.5);
                assert!(a.iter().all(|&s| s == sample), "overlap without clipping");
            }
            // Fade to half and back within one block: no step larger than the
            // gain change spread over the block.
            let limit = (28_000 / 2 / size + 1) as i32;
            let mut down = solo.clone();
            mix_block(&mut down, &zeros, 1.0, 0.5);
            assert_eq!(down[0], 28_000);
            assert!(down[size - 1] > 14_000 && down[size - 1] < 14_000 + 2 * limit as i16);
            let mut up = solo.clone();
            mix_block(&mut up, &zeros, 0.5, 1.0);
            for ramp in [&down, &up] {
                assert!(ramp
                    .windows(2)
                    .all(|s| (s[1] as i32 - s[0] as i32).abs() <= limit));
            }
            // Opposite full-scale samples while the weight moves: the result
            // moves smoothly between the two inputs.
            let mut a = vec![i16::MAX; size];
            let b = vec![i16::MIN; size];
            mix_block(&mut a, &b, 1.0, 0.0);
            assert!(a.windows(2).all(|s| s[1] <= s[0]));
        }
    }

    /// A microphone with a noise floor and speech, and a system track with
    /// speech in short bursts separated by 300 ms of digital zeros (Teams and
    /// Zoom): the level must not move with the pauses.
    #[test]
    fn mix_level_does_not_pump_at_short_pauses() {
        let rate = 48_000;
        let len = 14 * rate;
        let mut mic = vec![0i16; len];
        add_noise(&mut mic, 11, 3, 0);
        add_tone(&mut mic, rate, 440.0, 8_000.0, 0.5, 5.5);
        let mut system = vec![0i16; len];
        let mut start = 1.0;
        while start < 13.0 {
            add_tone(&mut system, rate, 300.0, 6_000.0, start, start + 0.2);
            start += 0.5;
        }
        for swap in [false, true] {
            let (a, b) = if swap {
                (&system, &mic)
            } else {
                (&mic, &system)
            };
            let out = mix_pcm(a, b, rate / 100);
            assert_eq!(out, mix_pcm(a, b, rate / 100), "deterministic PCM");
            let at = |seconds: f64| (seconds * rate as f64) as usize;
            // From the first overlap until 4 s after the microphone's last
            // speech: half of each track, in the bursts and in every pause.
            for i in at(1.0)..at(9.4) {
                let expected = (a[i] as i32 + b[i] as i32) as f64 / 2.0;
                assert!(
                    (out[i] as f64 - expected).abs() <= 1.0,
                    "sample {i} ({}s): {} vs {expected}",
                    i as f64 / rate as f64,
                    out[i]
                );
            }
            // Then the hold has run out and the gain has been released: the
            // remaining speaker is at unity and the idle noise floor is gone.
            for i in at(10.6)..len {
                assert_eq!(out[i], system[i], "sample {i}");
            }
        }
    }

    /// The other track is only noise (a few units, with a DC offset): speech
    /// keeps its full level, within 0.5 dB.
    #[test]
    fn mix_keeps_full_level_when_the_other_track_is_only_noise() {
        let rate = 48_000;
        let len = 8 * rate;
        for offset in [0, 40] {
            let mut speaker = vec![0i16; len];
            add_noise(&mut speaker, 21, 3, 0);
            add_tone(&mut speaker, rate, 440.0, 8_000.0, 1.0, 6.0);
            let mut noise = vec![0i16; len];
            add_noise(&mut noise, 22, 3, offset);
            for swap in [false, true] {
                let (a, b) = if swap {
                    (&noise, &speaker)
                } else {
                    (&speaker, &noise)
                };
                let out = mix_pcm(a, b, rate / 100);
                let speech = rate..6 * rate;
                let change = 20.0 * (rms(&out[speech.clone()]) / rms(&speaker[speech])).log10();
                assert!(
                    change.abs() < 0.5,
                    "speech changed by {change} dB (offset {offset}, swap {swap})"
                );
            }
        }
    }

    /// Both tracks at full scale at once: the sum would be twice full scale,
    /// but each track gets half and nothing is clipped.
    #[test]
    fn mix_never_clips_when_both_tracks_talk() {
        let rate = 16_000;
        let size = rate / 100;
        let square: Vec<i16> = (0..4 * rate)
            .map(|i| {
                if (i / 80) % 2 == 0 {
                    i16::MAX
                } else {
                    i16::MIN
                }
            })
            .collect();
        let out = mix_pcm(&square, &square, size);
        assert_eq!(out, square, "half of each track is the track itself");

        let mut other: Vec<i16> = square.iter().map(|&s| s.saturating_neg()).collect();
        other.rotate_left(40);
        let out = mix_pcm(&square, &other, size);
        for (i, &s) in out.iter().enumerate() {
            let expected = (square[i] as i32 + other[i] as i32) / 2;
            assert!((s as i32 - expected).abs() <= 1, "sample {i}");
        }

        // Random speech and pauses at full scale on both tracks, so the
        // weight moves around: every sample stays between the two inputs, which
        // a sum with gain steps could not promise.
        let mut state = 5u32;
        let mut next = move || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            state >> 16
        };
        let len = 60 * rate;
        let mut tracks = [vec![0i16; len], vec![0i16; len]];
        for track in &mut tracks {
            let mut i = 0;
            while i < len {
                let end = (i + (next() as usize % 2 * rate + rate / 10)).min(len);
                let kind = next() % 3;
                for s in &mut track[i..end] {
                    *s = match kind {
                        0 => 0,
                        1 => (next() % 5) as i16 - 2,
                        _ if next() % 2 == 0 => i16::MAX,
                        _ => i16::MIN,
                    };
                }
                i = end;
            }
        }
        let out = mix_pcm(&tracks[0], &tracks[1], size);
        for (i, &s) in out.iter().enumerate() {
            let (a, b) = (tracks[0][i], tracks[1][i]);
            assert!(s >= a.min(b) && s <= a.max(b), "sample {i}: {a} {b} -> {s}");
        }
        assert!(out.iter().any(|&s| s == i16::MAX) && out.iter().any(|&s| s == i16::MIN));
    }

    /// A third track cannot be mixed: fail instead of dropping it silently.
    #[test]
    fn mixing_more_than_two_tracks_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let track = ScannedTrack {
            kind: TrackKind::Microphone,
            offset_samples: 0,
            sources: vec![Source::Silence(1_000)],
            segment_count: 1,
        };
        let scanned = ScannedTracks {
            sample_rate: 48_000,
            tracks: vec![track.clone(), track.clone(), track],
            problems: vec![],
            complete: true,
        };
        let output = dir.path().join("mix.mp4");
        let error = encode_mix(Path::new("no-such-ffmpeg"), &scanned, &output).unwrap_err();
        assert!(
            error.to_string().contains("at most two tracks"),
            "{error:#}"
        );
        assert!(!output.exists());
    }

    #[test]
    fn mixes_without_clipping() {
        assert_eq!(mix_samples(1000, 2000), 1500);
        assert_eq!(mix_samples(i16::MAX, i16::MAX), i16::MAX);
        assert_eq!(mix_samples(-30000, -30000), -30000);
        assert_eq!(mix_samples(i16::MIN, i16::MIN), i16::MIN);
        assert_eq!(mix_samples(28000, 0), 14000);
        assert_eq!(mix_samples(0, -28000), -14000);
    }

    #[test]
    fn finalize_encodes_verifies_and_deletes_raw_tracks() {
        let Some(ffmpeg) = ffmpeg() else {
            eprintln!("ffmpeg not available, skipping");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        record(dir.path(), 3);
        let outcome = finalize_raw_tracks(dir.path(), Some(&ffmpeg));
        assert_eq!(outcome.status, AudioSaveStatus::Ok, "{}", outcome.message);
        assert!(!outcome.raw_kept);
        assert!(!dir.path().join(RAW_DIR).exists());
        for name in ["audio.mp4", "microphone.m4a", "system.m4a"] {
            let d = decoded_duration_seconds(&dir.path().join(name)).unwrap();
            assert!((d - 3.0).abs() < 0.2, "{name} is {d}s");
        }
    }

    /// An ffmpeg that cannot run: the final encode fails visibly and the raw
    /// tracks stay.
    #[test]
    fn unusable_ffmpeg_keeps_raw_tracks() {
        let dir = tempfile::tempdir().unwrap();
        record(dir.path(), 1);
        let missing = dir.path().join("no-such-ffmpeg");
        let outcome = finalize_raw_tracks(dir.path(), Some(&missing));
        assert_eq!(outcome.status, AudioSaveStatus::Failed);
        assert!(
            outcome.message.starts_with(KEPT_MESSAGE),
            "{}",
            outcome.message
        );
        assert!(outcome.raw_kept);
        assert!(has_raw_tracks(&dir.path().join(RAW_DIR)));
        assert!(!dir.path().join(MIXED_FILE).exists());
        assert_eq!(
            read_verified_status(&dir.path().join(RAW_DIR)),
            Some(AudioSaveStatus::Failed)
        );

        let not_found = finalize_raw_tracks(dir.path(), None);
        assert_eq!(not_found.status, AudioSaveStatus::Failed);
        assert!(has_raw_tracks(&dir.path().join(RAW_DIR)));
    }

    /// A merge whose result has the wrong length must not delete the raw
    /// tracks: a fake ffmpeg that writes a valid but short file.
    #[cfg(unix)]
    #[test]
    fn wrong_duration_keeps_raw_tracks() {
        let Some(real) = ffmpeg() else {
            eprintln!("ffmpeg not available, skipping");
            return;
        };
        for target in ["microphone", "system", "audio"] {
            let dir = tempfile::tempdir().unwrap();
            record(dir.path(), 3);
            // Reads all input but plays it three times too fast: a valid file of
            // a third of the length.
            let fake = dir.path().join("short-ffmpeg.sh");
            let script = format!(
            "#!/bin/bash\nargs=(\"$@\")\nout=\"${{args[-1]}}\"\nunset 'args[-1]'\nif [[ \"$out\" == *{target}* ]]; then\nexec \"{real}\" \"${{args[@]}}\" -af asetrate=144000 \"$out\"\nelse\nexec \"{real}\" \"${{args[@]}}\" \"$out\"\nfi\n",
            real = real.display()
        );
            std::fs::write(&fake, script).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

            let outcome = finalize_raw_tracks(dir.path(), Some(&fake));
            assert_eq!(
                outcome.status,
                AudioSaveStatus::Failed,
                "{}",
                outcome.message
            );
            assert!(
                outcome.message.contains("der blev optaget"),
                "{}",
                outcome.message
            );
            assert!(has_raw_tracks(&dir.path().join(RAW_DIR)));
            assert!(!dir.path().join(MIXED_FILE).exists());
        }
    }

    /// The three outputs are independent, so they are encoded at the same
    /// time (a three-hour finish took about twelve minutes one after another).
    /// A fake ffmpeg that waits until all three have started, and fails if
    /// they do not, proves it without depending on timing.
    #[cfg(unix)]
    #[test]
    fn outputs_are_encoded_concurrently() {
        let Some(real) = ffmpeg() else {
            eprintln!("ffmpeg not available, skipping");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        record(dir.path(), 2);
        let started = tempfile::tempdir().unwrap();
        let fake = dir.path().join("barrier-ffmpeg.sh");
        let script = format!(
            "#!/bin/bash\nargs=(\"$@\")\ntouch \"{started}/$$\"\nfor i in $(seq 1 300); do\n[ \"$(ls \"{started}\" | wc -l)\" -ge 3 ] && exec \"{real}\" \"${{args[@]}}\"\nsleep 0.1\ndone\necho 'encodes did not overlap' >&2\nexit 1\n",
            started = started.path().display(),
            real = real.display()
        );
        std::fs::write(&fake, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

        let outcome = finalize_raw_tracks(dir.path(), Some(&fake));
        assert_eq!(outcome.status, AudioSaveStatus::Ok, "{}", outcome.message);
        assert!(!dir.path().join(RAW_DIR).exists());
        for name in ["audio.mp4", "microphone.m4a", "system.m4a"] {
            assert!(dir.path().join(name).exists(), "{name} missing");
        }
    }

    /// One failing encode among concurrent ones keeps the raw tracks and
    /// leaves no half-written output behind.
    #[cfg(unix)]
    #[test]
    fn one_failing_encode_keeps_raw_tracks_and_removes_temps() {
        let Some(real) = ffmpeg() else {
            eprintln!("ffmpeg not available, skipping");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        record(dir.path(), 2);
        let fake = dir.path().join("failing-ffmpeg.sh");
        let script = format!(
            "#!/bin/bash\nargs=(\"$@\")\nout=\"${{args[-1]}}\"\nif [[ \"$out\" == *system* ]]; then\nexit 3\nfi\nexec \"{real}\" \"${{args[@]}}\"\n",
            real = real.display()
        );
        std::fs::write(&fake, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

        let outcome = finalize_raw_tracks(dir.path(), Some(&fake));
        assert_eq!(
            outcome.status,
            AudioSaveStatus::Failed,
            "{}",
            outcome.message
        );
        assert!(outcome.raw_kept);
        assert!(has_raw_tracks(&dir.path().join(RAW_DIR)));
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(
                !name.ends_with(".tmp") && !name.ends_with(".m4a") && !name.ends_with(".mp4"),
                "{name} left behind"
            );
        }
    }

    /// A stopped meeting whose background encode never ran (app closed) is
    /// finished at the next startup; a crashed one is left to recovery, and a
    /// meeting that keeps failing is retried a limited number of times.
    #[test]
    fn startup_finishes_stopped_meetings_only() {
        let recordings = tempfile::tempdir().unwrap();
        let stopped = recordings.path().join("stopped");
        let crashed = recordings.path().join("crashed");
        record(&stopped, 1);
        record(&crashed, 1);
        let raw = crashed.join(RAW_DIR);
        let mut manifest = read_manifest(&raw).unwrap();
        manifest.complete = false;
        write_manifest(&raw, &manifest).unwrap();
        std::fs::create_dir_all(recordings.path().join("empty")).unwrap();

        assert_eq!(
            pending_finalize_folders(recordings.path()),
            vec![stopped.clone()]
        );

        // FFmpeg missing: failed, kept, and retried only MAX_STARTUP_ATTEMPTS times.
        let missing = recordings.path().join("no-such-ffmpeg");
        for _ in 0..MAX_STARTUP_ATTEMPTS {
            let done = finalize_pending_recordings(recordings.path(), Some(&missing));
            assert_eq!(done.len(), 1);
            assert_eq!(done[0].1.status, AudioSaveStatus::Failed);
        }
        assert!(pending_finalize_folders(recordings.path()).is_empty());
        assert!(has_raw_tracks(&stopped.join(RAW_DIR)));
        assert!(has_raw_tracks(&crashed.join(RAW_DIR)));

        let Some(ffmpeg) = ffmpeg() else {
            eprintln!("ffmpeg not available, skipping the encode");
            return;
        };
        std::fs::remove_file(stopped.join(RAW_DIR).join(ATTEMPTS_FILE)).unwrap();
        let done = finalize_pending_recordings(recordings.path(), Some(&ffmpeg));
        assert_eq!(done.len(), 1);
        assert_eq!(
            done[0].1.status,
            AudioSaveStatus::Ok,
            "{}",
            done[0].1.message
        );
        assert!(stopped.join(MIXED_FILE).exists());
        assert!(!stopped.join(RAW_DIR).exists());
        assert!(pending_finalize_folders(recordings.path()).is_empty());
    }

    fn write_segment(path: &Path, samples: &[i16], header_samples: u64) {
        let mut file = File::create(path).unwrap();
        write_wav_header(&mut file, 48000, header_samples * 2).unwrap();
        file.seek(io::SeekFrom::Start(44)).unwrap();
        for s in samples {
            file.write_all(&s.to_le_bytes()).unwrap();
        }
    }
    use std::io::Seek;

    #[test]
    fn scan_repairs_lagging_headers_without_loss() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(segment_file_name(TrackKind::Microphone, 0));
        // Crash after the data write, before the header update.
        write_segment(&path, &[7; 1000], 600);
        let scanned = scan_raw_tracks(dir.path(), true).unwrap();
        assert!(scanned.problems.is_empty(), "{:?}", scanned.problems);
        assert_eq!(scanned.tracks[0].samples(), 1000);
        assert_eq!(inspect_wav(&path).unwrap().header_data_bytes, 2000);
    }

    #[test]
    fn decoder_rejects_empty_audio() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.wav");
        write_segment(&path, &[], 0);
        assert!(decoded_duration_seconds(&path).is_err());
    }

    #[test]
    fn decoder_rejects_truncation_shorter_than_duration_tolerance() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("short.wav");
        write_segment(&path, &[1; 1000], 2000);
        assert!(decoded_duration_seconds(&path).is_err());
    }

    #[test]
    fn recovery_salvages_truncated_last_segment_and_keeps_raw() {
        let Some(ffmpeg) = ffmpeg() else { return };
        let folder = tempfile::tempdir().unwrap();
        let raw = folder.path().join(RAW_DIR);
        std::fs::create_dir_all(&raw).unwrap();
        write_segment(
            &raw.join(segment_file_name(TrackKind::Microphone, 0)),
            &[1; 48000],
            48000,
        );
        write_segment(
            &raw.join(segment_file_name(TrackKind::Microphone, 1)),
            &[2; 48000],
            480000,
        );
        for _ in 0..2 {
            let outcome = recover_raw_tracks(folder.path(), Some(&ffmpeg));
            assert_eq!(
                outcome.status,
                AudioSaveStatus::Partial,
                "{}",
                outcome.message
            );
            assert_eq!(outcome.duration_seconds, 2.0);
            assert!(outcome.raw_kept);
            assert!(raw.exists());
            let duration = decoded_duration_seconds(&folder.path().join(MIXED_FILE)).unwrap();
            assert!((duration - 2.0).abs() < 0.1, "{duration}");
            assert_eq!(read_verified_status(&raw), Some(AudioSaveStatus::Partial));
        }
    }

    #[test]
    fn truncated_last_segment_gives_partial_with_the_other_pieces() {
        let dir = tempfile::tempdir().unwrap();
        write_manifest(
            dir.path(),
            &TrackManifest {
                version: 1,
                sample_rate: 48000,
                tracks: vec![ManifestTrack {
                    kind: TrackKind::Microphone,
                    offset_samples: 0,
                    recorded_samples: None,
                    lost_samples: 0,
                    segments: Vec::new(),
                }],
                complete: false,
                dropped_samples: 0,
            },
        )
        .unwrap();
        write_segment(
            &dir.path().join(segment_file_name(TrackKind::Microphone, 0)),
            &[1; 4800],
            4800,
        );
        write_segment(
            &dir.path().join(segment_file_name(TrackKind::Microphone, 1)),
            &[2; 4800],
            4800,
        );
        // Last segment: header claims 4800 samples, only 1000 made it.
        write_segment(
            &dir.path().join(segment_file_name(TrackKind::Microphone, 2)),
            &[3; 1000],
            4800,
        );
        let scanned = scan_raw_tracks(dir.path(), false).unwrap();
        assert_eq!(
            scanned.problems,
            vec!["microphone_002.wav er afkortet".to_string()]
        );
        assert_eq!(scanned.tracks[0].samples(), 4800 + 4800 + 1000);
        // A repairing scan does not hide the loss from the next run.
        for _ in 0..2 {
            let scanned = scan_raw_tracks(dir.path(), true).unwrap();
            assert_eq!(
                scanned.problems,
                vec!["microphone_002.wav er afkortet".to_string()]
            );
            assert_eq!(scanned.tracks[0].samples(), 4800 + 4800 + 1000);
        }

        // Unreadable last segment: skipped, the others remain.
        std::fs::write(
            dir.path().join(segment_file_name(TrackKind::Microphone, 2)),
            b"garbage",
        )
        .unwrap();
        let scanned = scan_raw_tracks(dir.path(), false).unwrap();
        assert_eq!(
            scanned.problems,
            vec!["microphone_002.wav er ødelagt".to_string()]
        );
        assert_eq!(scanned.tracks[0].samples(), 9600);

        if let Some(ffmpeg) = ffmpeg() {
            let folder = dir
                .path()
                .parent()
                .unwrap()
                .join(format!("meeting-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(&folder).unwrap();
            let raw = folder.join(RAW_DIR);
            std::fs::rename(dir.path(), &raw).unwrap();
            let outcome = finalize_raw_tracks(&folder, Some(&ffmpeg));
            assert_eq!(
                outcome.status,
                AudioSaveStatus::Partial,
                "{}",
                outcome.message
            );
            assert!(outcome.raw_kept, "raw tracks are only deleted on ok");
            assert!(raw.exists());
            assert!(folder.join(MIXED_FILE).exists());
            let d = decoded_duration_seconds(&folder.join(MIXED_FILE)).unwrap();
            assert!((d - 0.2).abs() < 0.1, "{d}");
            std::fs::remove_dir_all(&folder).unwrap();
        }
    }

    #[test]
    fn missing_middle_segment_keeps_the_time_axis() {
        let dir = tempfile::tempdir().unwrap();
        write_segment(
            &dir.path().join(segment_file_name(TrackKind::System, 0)),
            &[1; 100],
            100,
        );
        write_segment(
            &dir.path().join(segment_file_name(TrackKind::System, 2)),
            &[1; 100],
            100,
        );
        let scanned = scan_raw_tracks(dir.path(), false).unwrap();
        assert_eq!(scanned.problems, vec!["system_001.wav mangler".to_string()]);
        assert_eq!(
            scanned.tracks[0].samples(),
            200 + SEGMENT_LENGTH.as_secs() * 48000
        );
    }

    #[test]
    fn crash_recovery_loses_at_most_two_seconds() {
        // Drive the production track writers synchronously: a successful
        // channel send is not a completed write on a busy CI runner.
        for burst in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let raw = dir.path().join(RAW_DIR);
            std::fs::create_dir_all(&raw).unwrap();
            let mut writers = TrackKind::ALL.map(|kind| {
                TrackWriter::new(WavSegmentStorage::new(raw.clone(), kind, 48000), 48000)
            });
            let started = std::time::Instant::now();
            for step in 1..=1000u64 {
                let fed = step * 480;
                // A frozen clock also exercises commits by sample count,
                // as when queued audio arrives in a burst after a stall.
                let now = if burst {
                    started
                } else {
                    started + std::time::Duration::from_millis(step * 10)
                };
                for writer in &mut writers {
                    writer.push(&[0.2; 480], Some(fed));
                    assert_eq!(writer.tick(now), None);
                }
                // No finish/stop or forced commit. Each quiescent snapshot
                // models a crash here, before pending audio reaches disk.
                let scanned = scan_raw_tracks(&raw, false).unwrap();
                assert_eq!(scanned.tracks.len(), 2);
                for track in &scanned.tracks {
                    let recovered = track.samples();
                    assert!(recovered <= fed);
                    assert!(
                        fed - recovered <= 2 * 48000,
                        "burst {burst}, {:?}: fed {:.2}s, recovered {:.2}s",
                        track.kind,
                        fed as f64 / 48000.0,
                        recovered as f64 / 48000.0
                    );
                }
            }
        }
    }
}
