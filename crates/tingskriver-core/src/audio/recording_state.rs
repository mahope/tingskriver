use anyhow::Result;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::buffer_pool::AudioBufferPool;
use super::devices::AudioDevice;
use super::recording_writer::{StorageSendError, StorageSender};
use super::track_writer::TrackKind;

/// Reference point for the millisecond timestamps kept in atomics.
fn clock_ms() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn clock_ns() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// Time since a `clock_ms() + 1` stamp (0: never).
fn since(stamp: u64) -> Option<Duration> {
    match stamp {
        0 => None,
        last => Some(Duration::from_millis(clock_ms().saturating_sub(last - 1))),
    }
}

/// Device type for audio chunks
#[derive(Debug, Clone, PartialEq)]
pub enum DeviceType {
    Microphone,
    System,
}

/// Audio chunk with metadata for processing
#[derive(Debug, Clone)]
pub struct AudioChunk {
    pub data: Vec<f32>,
    pub sample_rate: u32,
    pub timestamp: f64,
    pub chunk_id: u64,
    pub device_type: DeviceType,
}

/// Processed audio chunk (post-VAD) for recording
#[derive(Debug, Clone)]
pub struct ProcessedAudioChunk {
    pub data: Vec<f32>,
    pub sample_rate: u32,
    pub timestamp: f64,
    pub device_type: DeviceType,
}

/// Comprehensive error types for audio system
#[derive(Debug, Clone)]
pub enum AudioError {
    DeviceDisconnected,
    StreamFailed,
    ProcessingFailed,
    TranscriptionFailed,
    ChannelClosed,
    InitializationFailed,
    ConfigurationError,
    PermissionDenied,
    BufferOverflow,
    SampleRateUnsupported,
}

impl AudioError {
    /// Check if error is recoverable (can attempt reconnection)
    pub fn is_recoverable(&self) -> bool {
        match self {
            // Device disconnect is now recoverable - we can attempt reconnection
            AudioError::DeviceDisconnected => true,
            AudioError::StreamFailed => true,
            AudioError::ProcessingFailed => true,
            AudioError::TranscriptionFailed => true,
            AudioError::ChannelClosed => false,
            AudioError::InitializationFailed => false,
            AudioError::ConfigurationError => false,
            AudioError::PermissionDenied => false,
            AudioError::BufferOverflow => true,
            AudioError::SampleRateUnsupported => false,
        }
    }

    /// Get user-friendly error message
    pub fn user_message(&self) -> &'static str {
        match self {
            AudioError::DeviceDisconnected => "Audio device was disconnected",
            AudioError::StreamFailed => "Audio stream encountered an error",
            AudioError::ProcessingFailed => "Audio processing failed",
            AudioError::TranscriptionFailed => "Speech transcription failed",
            AudioError::ChannelClosed => "Audio channel was closed unexpectedly",
            AudioError::InitializationFailed => "Failed to initialize audio system",
            AudioError::ConfigurationError => "Audio configuration error",
            AudioError::PermissionDenied => "Microphone permission denied",
            AudioError::BufferOverflow => "Audio buffer overflow",
            AudioError::SampleRateUnsupported => "Audio sample rate not supported",
        }
    }
}

/// Recording statistics
#[derive(Debug, Default)]
pub struct RecordingStats {
    pub chunks_processed: u64,
    pub total_duration: f64,
    pub last_activity: Option<Instant>,
}

/// A part of the recording made without its microphone, in seconds into the
/// recording. Without an `end`, the microphone did not come back.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MicrophoneGap {
    pub start: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<f64>,
}

/// Unified state management for audio recording
pub struct RecordingState {
    system_generation: Mutex<SystemGeneration>,
    // Core recording state
    is_recording: AtomicBool,
    is_paused: AtomicBool,
    active_origin_ns: AtomicU64,
    pause_clock_ns: AtomicU64,

    // Audio devices
    microphone_device: Mutex<Option<Arc<AudioDevice>>>,
    system_device: Mutex<Option<Arc<AudioDevice>>>,

    // Disk writer for the recording's tracks
    audio_sender: Mutex<Option<StorageSender>>,

    // Memory optimization
    buffer_pool: AudioBufferPool,

    // Error handling
    error_window: Mutex<std::collections::VecDeque<(Instant, bool)>>,
    error_count: AtomicU32,
    recoverable_error_count: AtomicU32,
    last_error: Mutex<Option<AudioError>>,
    error_callback: Mutex<Option<Box<dyn Fn(&AudioError) + Send + Sync>>>,

    // Statistics
    stats: Mutex<RecordingStats>,

    // Recording start time for accurate timestamps
    recording_start: Mutex<Option<Instant>>,
    // Pause time tracking
    pause_start: Mutex<Option<Instant>>,
    total_pause_duration: Mutex<std::time::Duration>,

    // Last time the microphone stream delivered any frames, and last time it
    // delivered sound (above SILENCE_PEAK), as `clock_ms() + 1` (0: none yet).
    // Only missing frames can make the device follower switch; silence (mute)
    // is merely logged.
    mic_last_frame_ms: AtomicU64,
    mic_last_sound_ms: AtomicU64,
    // Highest input peak per track since the UI last read it (`f32` bits;
    // non-negative floats order like their bits). Only the level bars read it.
    mic_peak_bits: AtomicU32,
    system_peak_bits: AtomicU32,
    // Device names whose capture stream reported an error, per stream kind,
    // until the device follower takes them.
    mic_stream_error: Mutex<Option<String>>,
    /// The parts of the recording made without its microphone.
    microphone_gaps: Mutex<Vec<MicrophoneGap>>,
    system_stream_error: Mutex<Option<String>>,
}

#[derive(Default)]
struct SystemGeneration {
    next: u64,
    active: u64,
    starts_at: f64,
    last_end: f64,
}

impl RecordingState {
    pub(super) fn new_system_generation(&self) -> u64 {
        let mut generation = self
            .system_generation
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        generation.next += 1;
        // Standalone capture callers have no manager; only the first stream
        // starts active. Every replacement waits for explicit installation.
        if generation.next == 1 {
            generation.active = 1;
        }
        generation.next
    }

    pub(super) fn activate_system_generation(&self, id: u64) {
        let mut generation = self
            .system_generation
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if generation.active != id {
            generation.starts_at = self
                .callback_position()
                .unwrap_or_default()
                .as_secs_f64()
                .max(generation.last_end);
            generation.active = id;
        }
    }

    pub(super) fn send_generation_chunk(
        &self,
        id: Option<u64>,
        mut chunk: AudioChunk,
        position: Option<f64>,
    ) -> Result<bool> {
        // Hold the gate through enqueue: activation cannot race a checked sender.
        let mut generation = self
            .system_generation
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if id.is_some_and(|id| id != generation.active) {
            return Ok(false);
        }
        if id.is_some() {
            if let Some(end) = position {
                // A candidate's DSP queue can still contain callbacks from before
                // installation. Keep only samples on its side of the handover.
                let keep = ((end - generation.starts_at).max(0.0) * chunk.sample_rate as f64)
                    .round() as usize;
                if keep == 0 {
                    return Ok(false);
                }
                if keep < chunk.data.len() {
                    chunk.data.drain(..chunk.data.len() - keep);
                }
            }
        }
        self.send_audio_chunk_at(chunk, position)?;
        if id.is_some() {
            if let Some(end) = position {
                generation.last_end = generation.last_end.max(end);
            }
        }
        Ok(true)
    }

    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            system_generation: Mutex::new(SystemGeneration::default()),
            is_recording: AtomicBool::new(false),
            is_paused: AtomicBool::new(false),
            active_origin_ns: AtomicU64::new(0),
            pause_clock_ns: AtomicU64::new(0),
            microphone_device: Mutex::new(None),
            system_device: Mutex::new(None),
            audio_sender: Mutex::new(None),
            buffer_pool: AudioBufferPool::new(16, 48000), // Pool of 16 buffers with 48kHz samples capacity
            error_window: Mutex::new(std::collections::VecDeque::new()),
            error_count: AtomicU32::new(0),
            recoverable_error_count: AtomicU32::new(0),
            last_error: Mutex::new(None),
            error_callback: Mutex::new(None),
            stats: Mutex::new(RecordingStats::default()),
            recording_start: Mutex::new(None),
            pause_start: Mutex::new(None),
            total_pause_duration: Mutex::new(std::time::Duration::ZERO),
            mic_last_frame_ms: AtomicU64::new(0),
            mic_last_sound_ms: AtomicU64::new(0),
            mic_peak_bits: AtomicU32::new(0),
            system_peak_bits: AtomicU32::new(0),
            mic_stream_error: Mutex::new(None),
            microphone_gaps: Mutex::new(Vec::new()),
            system_stream_error: Mutex::new(None),
        })
    }

    pub(super) fn note_callback_frames(&self, device_type: &DeviceType, has_frames: bool) {
        let now = clock_ms() + 1;
        if has_frames && *device_type == DeviceType::Microphone {
            self.mic_last_frame_ms.store(now, Ordering::Relaxed);
        }
    }

    /// Called from the capture worker for every non-empty buffer, with its
    /// peak level.
    pub fn note_input_buffer(&self, device_type: &DeviceType, peak: f32) {
        let level = if peak.is_finite() { peak.abs() } else { 0.0 };
        let bits = match device_type {
            DeviceType::Microphone => &self.mic_peak_bits,
            DeviceType::System => &self.system_peak_bits,
        };
        bits.fetch_max(level.to_bits(), Ordering::Relaxed);
        if *device_type != DeviceType::Microphone {
            return;
        }
        let now = clock_ms() + 1;
        self.mic_last_frame_ms.store(now, Ordering::Relaxed);
        if peak > super::device_follow::SILENCE_PEAK
            || self.mic_last_sound_ms.load(Ordering::Relaxed) == 0
        {
            self.mic_last_sound_ms.store(now, Ordering::Relaxed);
        }
    }

    /// The highest peak (0 to 1) of the microphone and the system track since
    /// the last call, for the level bars. Reading resets them.
    pub fn take_peaks(&self) -> (f32, f32) {
        let take = |bits: &AtomicU32| f32::from_bits(bits.swap(0, Ordering::Relaxed)).min(1.0);
        (take(&self.mic_peak_bits), take(&self.system_peak_bits))
    }

    /// A new microphone stream was opened: forget the old stream's frames.
    pub fn reset_mic_signal(&self) {
        self.mic_last_frame_ms.store(0, Ordering::Relaxed);
        self.mic_last_sound_ms.store(0, Ordering::Relaxed);
    }

    /// Time since the microphone stream last delivered any frames. `None`
    /// until the first buffer arrived.
    pub fn mic_since_frame(&self) -> Option<Duration> {
        since(self.mic_last_frame_ms.load(Ordering::Relaxed))
    }

    /// Time since the microphone last delivered sound rather than silent
    /// frames. `None` until the first buffer arrived.
    pub fn mic_since_sound(&self) -> Option<Duration> {
        since(self.mic_last_sound_ms.load(Ordering::Relaxed))
    }

    /// Called from the stream error callback. cpal ends a WASAPI stream after
    /// any error, so the stream on `device_name` delivers nothing more.
    pub fn note_stream_error(&self, device_type: &DeviceType, device_name: &str) {
        *self
            .stream_error_slot(device_type)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(device_name.to_string());
    }

    /// Take the device name of the last stream error for `device_type`.
    pub fn take_stream_error(&self, device_type: &DeviceType) -> Option<String> {
        self.stream_error_slot(device_type)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    fn stream_error_slot(&self, device_type: &DeviceType) -> &Mutex<Option<String>> {
        match device_type {
            DeviceType::Microphone => &self.mic_stream_error,
            DeviceType::System => &self.system_stream_error,
        }
    }

    fn microphone_gap_list(&self) -> std::sync::MutexGuard<'_, Vec<MicrophoneGap>> {
        self.microphone_gaps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The recording goes on without its microphone since `start`.
    pub fn note_microphone_lost(&self, start: f64) {
        let mut gaps = self.microphone_gap_list();
        if gaps.last().is_none_or(|gap| gap.end.is_some()) {
            gaps.push(MicrophoneGap { start, end: None });
        }
    }

    /// A microphone records again.
    pub fn note_microphone_back(&self, at: f64) {
        if let Some(gap) = self.microphone_gap_list().last_mut() {
            gap.end.get_or_insert(at);
        }
    }

    pub fn microphone_gaps(&self) -> Vec<MicrophoneGap> {
        self.microphone_gap_list().clone()
    }

    // Recording control
    pub fn start_recording(&self) -> Result<()> {
        self.microphone_gap_list().clear();
        self.active_origin_ns.store(clock_ns(), Ordering::Release);
        self.is_recording.store(true, Ordering::SeqCst);
        *self
            .recording_start
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Instant::now());
        self.error_window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.error_count.store(0, Ordering::SeqCst);
        self.recoverable_error_count.store(0, Ordering::SeqCst);
        *self
            .last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        Ok(())
    }

    pub fn stop_recording(&self) {
        self.is_recording.store(false, Ordering::SeqCst);
        self.is_paused.store(false, Ordering::SeqCst);
        // Clear pause tracking when stopping
        *self
            .pause_start
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        // CRITICAL: Clear audio sender to close the pipeline channel
        // This ensures the pipeline loop exits properly after processing all chunks
        *self
            .audio_sender
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        // CRITICAL: Clear device references to release microphone/speaker
        // Without this, Arc<AudioDevice> references persist and keep the mic active
        *self
            .microphone_device
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .system_device
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        log::info!("Recording stopped, device references cleared");
    }

    pub fn pause_recording(&self) -> Result<()> {
        if !self.is_recording() {
            return Err(anyhow::anyhow!("Cannot pause when not recording"));
        }
        if self.is_paused() {
            return Err(anyhow::anyhow!("Recording is already paused"));
        }

        self.pause_clock_ns.store(clock_ns(), Ordering::Release);
        self.is_paused.store(true, Ordering::SeqCst);
        *self
            .pause_start
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Instant::now());
        log::info!("Recording paused");
        Ok(())
    }

    pub fn resume_recording(&self) -> Result<()> {
        if !self.is_recording() {
            return Err(anyhow::anyhow!("Cannot resume when not recording"));
        }
        if !self.is_paused() {
            return Err(anyhow::anyhow!("Recording is not paused"));
        }

        // Calculate pause duration and add to total
        if let Some(pause_start) = self
            .pause_start
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            let pause_duration = pause_start.elapsed();
            *self
                .total_pause_duration
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) += pause_duration;
            log::info!(
                "Recording resumed after pause of {:.2}s",
                pause_duration.as_secs_f64()
            );
        }

        self.active_origin_ns.fetch_add(
            clock_ns().saturating_sub(self.pause_clock_ns.load(Ordering::Acquire)),
            Ordering::AcqRel,
        );
        self.is_paused.store(false, Ordering::SeqCst);
        Ok(())
    }

    pub fn is_recording(&self) -> bool {
        self.is_recording.load(Ordering::SeqCst)
    }

    pub fn is_paused(&self) -> bool {
        self.is_paused.load(Ordering::SeqCst)
    }

    pub(super) fn callback_position(&self) -> Option<Duration> {
        if !self.is_active() {
            return None;
        }
        Some(Duration::from_nanos(clock_ns().saturating_sub(
            self.active_origin_ns.load(Ordering::Acquire),
        )))
    }

    pub fn is_active(&self) -> bool {
        self.is_recording() && !self.is_paused()
    }

    // Device management
    pub fn set_microphone_device(&self, device: Arc<AudioDevice>) {
        *self
            .microphone_device
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(device);
    }

    pub fn set_system_device(&self, device: Arc<AudioDevice>) {
        *self
            .system_device
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(device);
    }

    pub fn get_microphone_device(&self) -> Option<Arc<AudioDevice>> {
        self.microphone_device
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn get_system_device(&self) -> Option<Arc<AudioDevice>> {
        self.system_device
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    // Recording writer
    pub fn set_audio_sender(&self, sender: StorageSender) {
        *self.audio_sender.lock().unwrap_or_else(|e| e.into_inner()) = Some(sender);
    }

    /// Drop the writer's sender so it drains its queue and finishes.
    pub fn close_audio_sender(&self) {
        *self.audio_sender.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Hand a captured chunk to the disk writer without blocking. A full
    /// queue drops the chunk and is reported by the writer, not here, so a
    /// slow disk never counts towards the "too many errors" stop.
    pub fn send_audio_chunk(&self, chunk: AudioChunk) -> Result<()> {
        // Don't send audio chunks when paused
        if self.is_paused() {
            return Ok(()); // Silently discard chunks while paused
        }

        self.send_audio_chunk_at(chunk, self.get_active_recording_duration())
    }

    pub(super) fn send_audio_chunk_at(
        &self,
        chunk: AudioChunk,
        position: Option<f64>,
    ) -> Result<()> {
        let kind = match chunk.device_type {
            DeviceType::Microphone => TrackKind::Microphone,
            DeviceType::System => TrackKind::System,
        };
        let result = {
            let guard = self.audio_sender.lock().unwrap_or_else(|e| e.into_inner());
            let Some(sender) = guard.as_ref() else {
                // Return an error when no sender is available (pipeline not ready)
                return Err(anyhow::anyhow!(
                    "Audio pipeline not ready - no sender available"
                ));
            };
            sender.send(kind, chunk.data, position)
        };
        match result {
            Ok(()) | Err(StorageSendError::Full) => {
                let mut stats = self.stats.lock().unwrap_or_else(|e| e.into_inner());
                stats.chunks_processed += 1;
                stats.last_activity = Some(Instant::now());
                Ok(())
            }
            Err(StorageSendError::Closed) => {
                Err(anyhow::anyhow!("Recording writer channel closed"))
            }
        }
    }

    pub(super) fn record_capture_loss(&self, samples: u64) {
        if let Some(sender) = self
            .audio_sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            sender.record_capture_loss(samples);
        }
    }

    // Error handling
    pub fn set_error_callback<F>(&self, callback: F)
    where
        F: Fn(&AudioError) + Send + Sync + 'static,
    {
        *self
            .error_callback
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Box::new(callback));
    }

    pub fn report_error(&self, error: AudioError) {
        self.report_error_at(error, Instant::now());
    }

    fn report_error_at(&self, error: AudioError, now: Instant) {
        let should_stop = {
            let mut window = self.error_window.lock().unwrap_or_else(|e| e.into_inner());
            while window.front().is_some_and(|(at, _)| {
                now.saturating_duration_since(*at) >= Duration::from_secs(60)
            }) {
                window.pop_front();
            }
            window.push_back((now, error.is_recoverable()));
            let count = window.len() as u32;
            let recoverable = window
                .iter()
                .filter(|(_, recoverable)| *recoverable)
                .count() as u32;
            self.error_count.store(count, Ordering::SeqCst);
            self.recoverable_error_count
                .store(recoverable, Ordering::SeqCst);
            !error.is_recoverable() || recoverable >= 10 || count >= 15
        };
        if should_stop && self.is_recording() {
            log::error!(
                "Stopping recording: {} (error limit within 60 seconds)",
                error.user_message()
            );
            self.stop_recording();
        }

        *self
            .last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(error.clone());

        // Call error callback if set
        if let Some(callback) = self
            .error_callback
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            callback(&error);
        }
    }

    pub fn get_error_count(&self) -> u32 {
        self.error_count.load(Ordering::SeqCst)
    }

    pub fn get_recoverable_error_count(&self) -> u32 {
        self.recoverable_error_count.load(Ordering::SeqCst)
    }

    pub fn get_last_error(&self) -> Option<AudioError> {
        self.last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Forget recoverable errors, e.g. those reported by a stream whose
    /// device was removed and has since been replaced, so device switches
    /// during a long meeting do not add up to the "too many errors" stop.
    pub fn clear_recoverable_errors(&self) {
        let last_is_recoverable = self
            .last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map_or(true, |e| e.is_recoverable());
        if last_is_recoverable {
            self.recoverable_error_count.store(0, Ordering::SeqCst);
            self.error_window
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            self.error_count.store(0, Ordering::SeqCst);
        }
    }

    pub fn has_fatal_error(&self) -> bool {
        if let Some(error) = &*self
            .last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
        {
            !error.is_recoverable() && self.error_count.load(Ordering::SeqCst) > 0
        } else {
            false
        }
    }

    // Statistics
    pub fn get_stats(&self) -> RecordingStats {
        self.stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn get_recording_duration(&self) -> Option<f64> {
        self.recording_start
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .map(|start| start.elapsed().as_secs_f64())
    }

    pub fn get_active_recording_duration(&self) -> Option<f64> {
        self.recording_start
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .map(|start| {
                let total_duration = start.elapsed().as_secs_f64();
                let pause_duration = self.get_total_pause_duration();
                let current_pause = if self.is_paused() {
                    self.pause_start
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .map(|p| p.elapsed().as_secs_f64())
                        .unwrap_or(0.0)
                } else {
                    0.0
                };
                total_duration - pause_duration - current_pause
            })
    }

    pub fn get_total_pause_duration(&self) -> f64 {
        self.total_pause_duration
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_secs_f64()
    }

    pub fn get_current_pause_duration(&self) -> Option<f64> {
        if self.is_paused() {
            self.pause_start
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .map(|start| start.elapsed().as_secs_f64())
        } else {
            None
        }
    }

    // Memory management
    pub fn get_buffer_pool(&self) -> AudioBufferPool {
        self.buffer_pool.clone()
    }

    // Cleanup
    pub fn cleanup(&self) {
        self.stop_recording();
        *self
            .microphone_device
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .system_device
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .audio_sender
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .error_callback
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = RecordingStats::default();
        *self
            .recording_start
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .pause_start
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .total_pause_duration
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = std::time::Duration::ZERO;
        self.error_window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.error_count.store(0, Ordering::SeqCst);
        self.recoverable_error_count.store(0, Ordering::SeqCst);

        // Clear buffer pool to free memory
        self.buffer_pool.clear();
    }
}

impl super::device_follow::MicSignal for RecordingState {
    fn since_frame(&self) -> Option<Duration> {
        self.mic_since_frame()
    }

    fn since_sound(&self) -> Option<Duration> {
        self.mic_since_sound()
    }

    fn reset(&self) {
        self.reset_mic_signal();
    }
}

impl Default for RecordingState {
    fn default() -> Self {
        Self {
            system_generation: Mutex::new(SystemGeneration::default()),
            is_recording: AtomicBool::new(false),
            is_paused: AtomicBool::new(false),
            active_origin_ns: AtomicU64::new(0),
            pause_clock_ns: AtomicU64::new(0),
            microphone_device: Mutex::new(None),
            system_device: Mutex::new(None),
            audio_sender: Mutex::new(None),
            buffer_pool: AudioBufferPool::new(16, 48000), // Pool of 16 buffers with 48kHz samples capacity
            error_window: Mutex::new(std::collections::VecDeque::new()),
            error_count: AtomicU32::new(0),
            recoverable_error_count: AtomicU32::new(0),
            last_error: Mutex::new(None),
            error_callback: Mutex::new(None),
            stats: Mutex::new(RecordingStats::default()),
            recording_start: Mutex::new(None),
            pause_start: Mutex::new(None),
            total_pause_duration: Mutex::new(std::time::Duration::ZERO),
            mic_last_frame_ms: AtomicU64::new(0),
            mic_last_sound_ms: AtomicU64::new(0),
            mic_peak_bits: AtomicU32::new(0),
            system_peak_bits: AtomicU32::new(0),
            mic_stream_error: Mutex::new(None),
            microphone_gaps: Mutex::new(Vec::new()),
            system_stream_error: Mutex::new(None),
        }
    }
}

// Thread-safe cloning for RecordingStats
impl Clone for RecordingStats {
    fn clone(&self) -> Self {
        Self {
            chunks_processed: self.chunks_processed,
            total_duration: self.total_duration,
            last_activity: self.last_activity,
        }
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)] // Synchronous tests read the WAV files directly.
mod poisoning_tests {
    use super::*;

    #[test]
    fn peaks_are_kept_per_track_until_read() {
        let state = RecordingState::default();
        assert_eq!(state.take_peaks(), (0.0, 0.0));
        state.note_input_buffer(&DeviceType::Microphone, 0.25);
        state.note_input_buffer(&DeviceType::Microphone, 0.5);
        state.note_input_buffer(&DeviceType::Microphone, 0.125);
        state.note_input_buffer(&DeviceType::System, 1.5);
        state.note_input_buffer(&DeviceType::System, f32::NAN);
        // The highest peak since the last read, clamped to 1.
        assert_eq!(state.take_peaks(), (0.5, 1.0));
        assert_eq!(state.take_peaks(), (0.0, 0.0));
    }

    #[test]
    fn replacement_trims_queued_audio_before_activation() {
        use super::super::recording_writer::{spawn_writer, LogObserver};
        use super::super::track_writer::read_wav_samples;
        let dir = tempfile::tempdir().unwrap();
        let state = RecordingState::default();
        let (sender, writer) =
            spawn_writer(dir.path().to_path_buf(), 1000, Arc::new(LogObserver)).unwrap();
        state.set_audio_sender(sender);
        let old = state.new_system_generation();
        let new = state.new_system_generation();
        let send = |id, device_type, data, end| {
            state
                .send_generation_chunk(
                    id,
                    AudioChunk {
                        data,
                        sample_rate: 1000,
                        timestamp: 0.0,
                        chunk_id: 1,
                        device_type,
                    },
                    Some(end),
                )
                .unwrap()
        };
        assert!(send(Some(old), DeviceType::System, vec![0.25; 1000], 1.0));
        assert!(send(None, DeviceType::Microphone, vec![0.5; 1000], 1.0));
        state.activate_system_generation(new);
        assert!(!send(Some(old), DeviceType::System, vec![0.9; 100], 1.1));
        // This callback was captured before installation but processed afterwards.
        assert!(!send(Some(new), DeviceType::System, vec![0.9; 100], 1.0));
        let mut crossing = vec![0.9; 100];
        crossing.extend_from_slice(&[0.5; 100]);
        assert!(send(Some(new), DeviceType::System, crossing, 1.1));
        assert!(send(Some(new), DeviceType::System, vec![0.5; 100], 1.2));
        assert!(send(None, DeviceType::Microphone, vec![0.5; 200], 1.2));
        state.close_audio_sender();
        let summary = writer.join().unwrap();
        assert_eq!(summary.tracks.len(), 2);
        for (_, track) in &summary.tracks {
            assert_eq!(track.offset_samples, 0);
            assert_eq!(track.written_samples, 1200);
            assert_eq!(track.silence_samples, 0);
        }
        let mut samples = Vec::new();
        read_wav_samples(
            &mut std::fs::File::open(dir.path().join("system_000.wav")).unwrap(),
            0,
            2000,
            &mut samples,
        )
        .unwrap();
        assert_eq!(samples.len(), 1200);
        assert!(samples[..1000]
            .iter()
            .all(|&s| s == (0.25 * i16::MAX as f32).round() as i16));
        assert!(samples[1000..]
            .iter()
            .all(|&s| s == (0.5 * i16::MAX as f32).round() as i16));
    }

    #[test]
    fn only_active_generation_reaches_disk_on_shared_timeline() {
        use super::super::recording_writer::{spawn_writer, LogObserver};
        use super::super::track_writer::{read_wav_samples, WAV_HEADER_LEN};
        let dir = tempfile::tempdir().unwrap();
        let state = RecordingState::default();
        let (sender, writer) =
            spawn_writer(dir.path().to_path_buf(), 1000, Arc::new(LogObserver)).unwrap();
        state.set_audio_sender(sender);
        let old = state.new_system_generation();
        let new = state.new_system_generation();
        state.activate_system_generation(old);
        let send = |id, device_type, value, end| {
            state
                .send_generation_chunk(
                    id,
                    AudioChunk {
                        data: vec![value; 100],
                        sample_rate: 1000,
                        timestamp: 0.0,
                        chunk_id: 1,
                        device_type,
                    },
                    Some(end),
                )
                .unwrap()
        };
        // Opening a candidate must not write alongside the installed stream.
        assert!(!send(Some(new), DeviceType::System, 0.9, 0.1));
        assert!(send(Some(old), DeviceType::System, 0.25, 0.1));
        assert!(send(None, DeviceType::Microphone, 0.5, 0.1));
        state.activate_system_generation(new);
        for end in [0.2, 0.3, 0.4] {
            assert!(!send(Some(old), DeviceType::System, 0.9, end));
            assert!(send(Some(new), DeviceType::System, 0.5, end));
            assert!(send(None, DeviceType::Microphone, 0.5, end));
        }
        state.close_audio_sender();
        let summary = writer.join().unwrap();
        assert_eq!(summary.tracks.len(), 2);
        for (_, track) in &summary.tracks {
            assert_eq!(track.offset_samples, 0);
            assert_eq!(track.written_samples, 400);
            assert_eq!(track.silence_samples, 0);
        }
        let path = dir.path().join("system_000.wav");
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            WAV_HEADER_LEN + 800
        );
        let mut samples = Vec::new();
        read_wav_samples(
            &mut std::fs::File::open(path).unwrap(),
            0,
            400,
            &mut samples,
        )
        .unwrap();
        assert!(samples[..100]
            .iter()
            .all(|&s| s == (0.25 * i16::MAX as f32).round() as i16));
        assert!(samples[100..]
            .iter()
            .all(|&s| s == (0.5 * i16::MAX as f32).round() as i16));
    }

    #[test]
    fn recoverable_errors_spread_over_an_hour_do_not_stop_recording() {
        let state = RecordingState::default();
        state.start_recording().unwrap();
        let start = Instant::now();
        for n in 0..20 {
            state.report_error_at(
                AudioError::StreamFailed,
                start + Duration::from_secs(n * 180),
            );
            assert!(state.is_recording(), "stopped after error {}", n + 1);
        }
    }

    #[test]
    fn error_burst_stops_but_expired_errors_do_not_count() {
        let state = RecordingState::default();
        state.start_recording().unwrap();
        let start = Instant::now();
        for n in 0..9 {
            state.report_error_at(AudioError::StreamFailed, start + Duration::from_secs(n));
        }
        state.report_error_at(AudioError::StreamFailed, start + Duration::from_secs(60));
        assert!(state.is_recording());
        state.report_error_at(AudioError::StreamFailed, start + Duration::from_secs(61));
        assert!(state.is_recording());
        for _ in 0..8 {
            state.report_error_at(AudioError::StreamFailed, start + Duration::from_secs(62));
        }
        assert!(!state.is_recording());
    }

    #[test]
    fn recording_can_restart_after_a_thread_panics_with_state_locked() {
        let state = Arc::new(RecordingState::default());
        let worker_state = Arc::clone(&state);
        let result = std::thread::spawn(move || {
            let _guard = worker_state.recording_start.lock();
            panic!("simulate a worker failure while holding recording state");
        })
        .join();
        assert!(result.is_err());
        assert!(state.start_recording().is_ok());
        assert!(state.is_recording());
        state.stop_recording();
        assert!(state.start_recording().is_ok());
        assert!(state.get_recording_duration().is_some());
    }

    #[test]
    fn every_state_lock_can_be_reused_after_unwind() {
        macro_rules! check_lock {
            ($field:ident) => {{
                let state = Arc::new(RecordingState::default());
                let worker_state = Arc::clone(&state);
                assert!(std::thread::spawn(move || {
                    let _guard = worker_state.$field.lock();
                    panic!("simulate a worker failure");
                })
                .join()
                .is_err());
                state.cleanup();
                state.note_stream_error(&DeviceType::Microphone, "test microphone");
                state.note_stream_error(&DeviceType::System, "test system");
                assert!(state.start_recording().is_ok());
                assert!(state.pause_recording().is_ok());
                assert!(state.resume_recording().is_ok());
                state.stop_recording();
                assert!(!state.is_recording());
            }};
        }
        check_lock!(recording_start);
        check_lock!(pause_start);
        check_lock!(total_pause_duration);
        check_lock!(microphone_device);
        check_lock!(system_device);
        check_lock!(audio_sender);
        check_lock!(last_error);
        check_lock!(error_callback);
        check_lock!(stats);
        check_lock!(mic_stream_error);
        check_lock!(system_stream_error);
    }
}
