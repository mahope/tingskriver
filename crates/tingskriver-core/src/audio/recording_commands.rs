// audio/recording_commands.rs
//
// Slim Tauri command layer for recording functionality.
// Delegates to transcription and recording modules for actual implementation.

use crate::host::{HostExt, HostHandle, ListenerId};
use anyhow::Result;
use log::{debug, error, info, warn};
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

use super::device_monitor::{DeviceEvent, DeviceMonitorType};
use super::finalize::{AudioSaveStatus, KEPT_MESSAGE};
use super::recording_saver::SaveResult;
use super::{
    default_input_device,  // Get default microphone
    default_output_device, // Get default system audio
    parse_audio_device,
    RecordingManager,
};

// Import transcription modules
use super::transcription::reset_speech_detected_flag;

// Re-export TranscriptUpdate for backward compatibility
pub use super::transcription::TranscriptUpdate;

// ============================================================================
// GLOBAL STATE
// ============================================================================

// Simple recording state tracking
static IS_RECORDING: AtomicBool = AtomicBool::new(false);

/// True for the whole `stop_recording` tail (manager taken -> `recording-stopped`
/// emitted). `IS_RECORDING` must stay true through the tail — the frontend polls
/// it to keep the stop UI up — so the mic-disconnect fallback checks this flag
/// too, otherwise a fallback queued before Stop retries against a taken manager
/// and surfaces a spurious "Microphone fallback failed" toast.
static IS_RECORDING_STOPPING: AtomicBool = AtomicBool::new(false);

/// Set while the app is about to exit (the Tauri app's move to the GPUI app),
/// so no recording starts that the exit would cut off.
static RECORDINGS_BLOCKED: AtomicBool = AtomicBool::new(false);

/// Recording is live and not being torn down — the only state in which the
/// mic-disconnect fallback should run or report.
fn recording_live() -> bool {
    IS_RECORDING.load(Ordering::SeqCst) && !IS_RECORDING_STOPPING.load(Ordering::SeqCst)
}

/// Recording is live AND the global manager is still the session `s` belongs to.
/// Used by the mic-disconnect fallback to refuse acting on a *later* recording
/// after a Stop/Start swapped the manager out from under an in-flight task.
///
/// NOTE: this locks `RECORDING_MANAGER`. Never call it while already holding
/// that lock (e.g. inside a `RECORDING_MANAGER.lock()` scope) — the std Mutex
/// is non-reentrant and it would self-deadlock. All current callers invoke it
/// outside any held lock; keep it that way.
pub(super) fn session_live(s: &Arc<super::RecordingState>) -> bool {
    recording_live()
        && RECORDING_MANAGER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map_or(false, |m| Arc::ptr_eq(m.get_state(), s))
}

/// RAII guard for the stop-tail flag. Sets `IS_RECORDING_STOPPING` true on
/// construction and clears it on Drop — including during unwind — so a panic
/// anywhere in the ~320-line stop tail can't leave the flag stuck true and
/// silently kill the mic-disconnect fallback for every later recording.
///
/// This unwind-clears behaviour depends on `panic = "unwind"` (the default).
/// If a release profile ever sets `panic = "abort"`, Drop won't run on panic
/// and the stuck-flag failure mode returns — add a start-time reset then.
struct StoppingGuard;
impl StoppingGuard {
    fn try_new() -> Option<Self> {
        IS_RECORDING_STOPPING
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| StoppingGuard)
    }
}
impl Drop for StoppingGuard {
    fn drop(&mut self) {
        IS_RECORDING_STOPPING.store(false, Ordering::SeqCst);
    }
}

/// Shared start-path finalize. Both start commands MUST call this so a new
/// start path can't silently ship with a per-session flag left unreset (e.g.
/// the mic-recovery budget already exhausted).
fn finalize_recording_start() {
    info!("🔍 Setting IS_RECORDING to true and resetting SPEECH_DETECTED_EMITTED");
    IS_RECORDING.store(true, Ordering::SeqCst);
    MIC_FALLBACK_FAILED_ATTEMPTS.store(0, Ordering::SeqCst); // fresh mic-recovery budget per session
    reset_speech_detected_flag(); // reset speech-detected emit latch for the new session
}

// Global recording manager to keep it alive during recording
pub(super) static RECORDING_MANAGER: Mutex<Option<RecordingManager>> = Mutex::new(None);

// Listener ID for proper cleanup - prevents microphone from staying active after recording stops
static TRANSCRIPT_LISTENER_ID: Mutex<Option<ListenerId>> = Mutex::new(None);

// ============================================================================
// PUBLIC TYPES
// ============================================================================

#[derive(Debug, Deserialize)]
pub struct RecordingArgs {
    pub save_path: String,
}

#[derive(Debug, Serialize, Clone)]
pub struct TranscriptionStatus {
    pub chunks_in_queue: usize,
    pub is_processing: bool,
    pub last_activity_ms: u64,
}

fn install_recording_error_callback(manager: &RecordingManager, app: &HostHandle) {
    let app = app.clone();
    let state = Arc::downgrade(manager.get_state());
    let runtime = tokio::runtime::Handle::current();
    let notified = AtomicBool::new(false);
    manager.set_error_callback(move |error| {
        let _ = app.emit("recording-error", error.user_message());
        let Some(session) = state.upgrade() else {
            return;
        };
        if !session.is_recording() && !notified.swap(true, Ordering::SeqCst) {
            let app = app.clone();
            let reason = error.user_message().to_string();
            // Run teardown outside the DSP worker: stop joins that worker.
            runtime.spawn(async move {
                // Startup publishes the manager and emits recording-started under this lock.
                let _startup_guard = super::common::acquire_engine_lifecycle_lock().await;
                if !session_live(&session) {
                    return;
                }
                if let Err(error) = stop_recording_with_reason(app, Some(reason), None).await {
                    error!("Internal recording stop failed: {}", error);
                }
            });
        }
    });
}

fn map_recording_start_error(app: &HostHandle, error: anyhow::Error) -> String {
    app.refresh_status_ui();
    error!("Failed to start recording: {error:#}");
    format!("Failed to start recording: {error}")
}

// ============================================================================
// DEVICE RESOLUTION
// ============================================================================

/// Resolve the microphone to record with: requested device (if it actually
/// enumerates) → system default → none (system-audio-only recording).
///
/// The device picker has no "no microphone" option: choosing "Default
/// Microphone" sends `None`, so `None` here means "use the system default",
/// NOT "record without a mic". A specifically-requested mic that isn't in
/// cpal's current enumeration (a stale saved device, or a Continuity
/// "iPhone Microphone" that isn't available right now) is downgraded to the
/// system default — the same `default_input_device()` helper the
/// mid-recording disconnect path uses — so start never hard-fails with
/// "Device not found".
///
/// Emits at most one event per call:
/// - `mic-device-switched` — a specific mic was requested but unavailable,
///   and we fell back to the default (reuses the existing frontend listener).
/// - `mic-unavailable` — no usable mic at all; recording proceeds with
///   system audio only. If system audio is also unavailable, start_streams'
///   own guard reports it.
/// Resolving `None` to the default is the user's actual choice, so it's silent.
///
/// ponytail: sync pre-flight substitution (matches Pro), not catch-and-retry —
/// stream.rs keeps its hard-fail as the last line of defense. cpal calls
/// block briefly either way.
fn resolve_mic_or_default(
    app: &HostHandle,
    requested_name: Option<&str>,
) -> Option<Arc<super::AudioDevice>> {
    use cpal::traits::{DeviceTrait, HostTrait};

    let requested_specific = requested_name.is_some();

    if let Some(name) = requested_name {
        match parse_audio_device(name) {
            Ok(device) => {
                let exists = cpal::default_host()
                    .input_devices()
                    .map(|mut it| it.any(|d| d.name().map(|n| n == device.name).unwrap_or(false)))
                    .unwrap_or(false);
                if exists {
                    info!("✅ Using requested microphone: '{}'", device.name);
                    return Some(Arc::new(device));
                }
                warn!(
                    "⚠️ Requested mic '{}' not enumerated — falling back to system default",
                    device.name
                );
            }
            Err(e) => {
                warn!(
                    "⚠️ Requested mic '{}' not available: {} — falling back to system default",
                    name, e
                );
            }
        }
    }

    match default_input_device() {
        Ok(device) => {
            info!("✅ Using default microphone: '{}'", device.name);
            if requested_specific {
                // Tell the user their selected mic wasn't available and which
                // mic is actually recording. Reuses the mic-device-switched
                // listener the disconnect path wires up.
                let _ = app.emit(
                    "mic-device-switched",
                    serde_json::json!({ "device_name": device.name }),
                );
            }
            Some(Arc::new(device))
        }
        Err(e) => {
            warn!(
                "❌ No microphone available: {} — recording system audio only",
                e
            );
            let _ = app.emit("mic-unavailable", serde_json::json!({}));
            None
        }
    }
}

/// System-audio analog of `resolve_mic_or_default`: `Some(name)` -> parse it,
/// falling back to the default output if unparseable; `None` ("Default System
/// Audio" in the UI) -> default output. Returns `None` only when no output
/// device exists — system audio is optional, mic-only recording proceeds.
///
/// ponytail: no cpal enumeration check (unlike the mic helper) — Linux system
/// devices are Pulse/ALSA monitor *inputs* tagged Output, so output_devices()
/// would false-negative them. stream.rs still hard-fails on a missing device.
fn resolve_system_or_default(requested_name: Option<&str>) -> Option<Arc<super::AudioDevice>> {
    if let Some(name) = requested_name {
        match parse_audio_device(name) {
            Ok(device) => {
                info!("✅ Using requested system audio: '{}'", device.name);
                return Some(Arc::new(device));
            }
            Err(e) => warn!(
                "⚠️ Requested system audio '{}' not available: {} — falling back to system default",
                name, e
            ),
        }
    }

    match default_output_device() {
        Ok(device) => {
            info!("✅ Using default system audio: '{}'", device.name);
            Some(Arc::new(device))
        }
        Err(e) => {
            warn!(
                "⚠️ No system audio available: {} — recording will continue with microphone only",
                e
            );
            None
        }
    }
}

/// Wake idle audio hardware before checking microphone callbacks, and finish
/// validation before creating any recording resources.
#[cfg(target_os = "macos")]
async fn prepare_audio_for_recording(
    system_device: Option<&super::AudioDevice>,
) -> Result<(), String> {
    use cpal::traits::{DeviceTrait, HostTrait};

    let wake_name = system_device.map(|s| s.name.clone()).or_else(|| {
        cpal::default_host()
            .default_output_device()
            .and_then(|d| d.name().ok())
    });
    if let Some(name) = wake_name {
        if let Err(e) = super::recording_manager::wake_audio_connection(&name).await {
            warn!("[AUDIO_WAKE] Wake failed: {} — proceeding anyway", e);
        }
    }

    if let Err(e) = super::devices::verify_microphone_access().await {
        error!("Microphone access verification failed: {}", e);
        return Err(format!("Microphone access required: {}", e));
    }
    Ok(())
}

// ============================================================================
// RECORDING COMMANDS
// ============================================================================

/// Start recording with default devices
pub async fn start_recording(app: HostHandle) -> Result<(), String> {
    start_recording_with_meeting_name(app, None).await
}

/// Start recording with default devices and optional meeting name
pub async fn start_recording_with_meeting_name(
    app: HostHandle,
    meeting_name: Option<String>,
) -> Result<(), String> {
    info!(
        "Starting recording with default devices, named meeting: {}",
        meeting_name.is_some()
    );

    let engine_lifecycle_guard = super::common::acquire_engine_lifecycle_lock().await;

    // Check if already recording
    let current_recording_state = IS_RECORDING.load(Ordering::SeqCst);
    info!("🔍 IS_RECORDING state check: {}", current_recording_state);
    if current_recording_state {
        return Err("Recording already in progress".to_string());
    }
    if RECORDINGS_BLOCKED.load(Ordering::SeqCst) {
        return Err("The app is closing, recording cannot start".to_string());
    }

    // No transcription model or speech runtime is needed to record: the
    // transcript is made from the saved audio after the meeting.

    // Notify frontend that startup has begun (surfaces STARTING state)
    app.emit(
        "recording-starting",
        serde_json::json!({
            "message": "Recording initialization started"
        }),
    )
    .map_err(|e| e.to_string())?;

    // Load the device preferences. The audio is always saved (the old
    // auto_save = false mode only kept live transcripts, which no longer exist).
    let (preferred_mic_name, preferred_system_name) =
        match super::recording_preferences::load_recording_preferences(&app).await {
            Ok(prefs) => {
                info!(
                    "📋 Loaded recording preferences: preferred_mic={:?}, preferred_system={:?}",
                    prefs.preferred_mic_device, prefs.preferred_system_device
                );
                (prefs.preferred_mic_device, prefs.preferred_system_device)
            }
            Err(e) => {
                warn!(
                    "Failed to load recording preferences, using defaults: {}",
                    e
                );
                (None, None)
            }
        };

    #[cfg(not(target_os = "macos"))]
    let microphone_device = resolve_mic_or_default(&app, preferred_mic_name.as_deref());

    let system_device = resolve_system_or_default(preferred_system_name.as_deref());

    #[cfg(target_os = "macos")]
    prepare_audio_for_recording(system_device.as_deref()).await?;

    #[cfg(target_os = "macos")]
    let microphone_device = resolve_mic_or_default(&app, preferred_mic_name.as_deref());

    // Async-first approach - no more blocking operations!
    info!("🚀 Starting async recording initialization");

    // Create new recording manager only after startup validation succeeds
    let mut manager = RecordingManager::new();

    // Always ensure a meeting name is set so incremental saver initializes
    let effective_meeting_name = meeting_name.clone().unwrap_or_else(|| {
        // Example: Meeting 2025-10-03_08-25-23
        let now = chrono::Local::now();
        format!("Meeting {}", now.format("%Y-%m-%d_%H-%M-%S"))
    });
    manager.set_meeting_name(Some(effective_meeting_name));

    // Set up error callback
    install_recording_error_callback(&manager, &app);

    // Start recording with resolved devices
    manager
        .start_recording(&app, microphone_device, system_device)
        .await
        .map_err(|error| map_recording_start_error(&app, error))?;

    // Take the device event receiver BEFORE storing manager globally.
    // A background task will process device events (hot-swap) without frontend polling.
    let device_event_receiver = manager.take_device_event_receiver();
    let session = manager.get_state().clone();

    // Store the manager globally to keep it alive
    {
        let mut global_manager = RECORDING_MANAGER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *global_manager = Some(manager);
    }

    // Spawn background device event processor (mic-disconnect fallback).
    // Windows follows the default devices instead (mic and loopback).
    #[cfg(target_os = "windows")]
    super::windows_device_follower::spawn(
        app.clone(),
        session,
        device_event_receiver,
        preferred_mic_name,
        preferred_system_name,
    );
    #[cfg(not(target_os = "windows"))]
    if let Some(receiver) = device_event_receiver {
        spawn_device_event_processor(app.clone(), receiver, session);
    }

    // Flip recording live + reset per-session flags (speech-detected latch,
    // mic-recovery budget). Shared with the other start path — see helper.
    finalize_recording_start();

    // Emit success event
    app.emit(
        "recording-started",
        serde_json::json!({
            "message": "Recording started successfully with parallel processing",
            "devices": ["Default Microphone", "Default System Audio"],
            "workers": 3
        }),
    )
    .map_err(|e| e.to_string())?;

    drop(engine_lifecycle_guard);

    // Update tray menu to reflect recording state
    app.refresh_status_ui();

    info!("✅ Recording started successfully with async-first approach");

    Ok(())
}

/// Start recording with specific devices
pub async fn start_recording_with_devices(
    app: HostHandle,
    mic_device_name: Option<String>,
    system_device_name: Option<String>,
) -> Result<(), String> {
    start_recording_with_devices_and_meeting(app, mic_device_name, system_device_name, None).await
}

/// Start recording with specific devices and optional meeting name
pub async fn start_recording_with_devices_and_meeting(
    app: HostHandle,
    mic_device_name: Option<String>,
    system_device_name: Option<String>,
    meeting_name: Option<String>,
) -> Result<(), String> {
    info!(
        "Starting recording with specific devices: mic={:?}, system={:?}, named meeting: {}",
        mic_device_name,
        system_device_name,
        meeting_name.is_some()
    );

    let engine_lifecycle_guard = super::common::acquire_engine_lifecycle_lock().await;

    // Check if already recording
    let current_recording_state = IS_RECORDING.load(Ordering::SeqCst);
    info!("🔍 IS_RECORDING state check: {}", current_recording_state);
    if current_recording_state {
        return Err("Recording already in progress".to_string());
    }
    if RECORDINGS_BLOCKED.load(Ordering::SeqCst) {
        return Err("The app is closing, recording cannot start".to_string());
    }

    // No transcription model or speech runtime is needed to record: the
    // transcript is made from the saved audio after the meeting.

    // Notify frontend that startup has begun (surfaces STARTING state)
    app.emit(
        "recording-starting",
        serde_json::json!({
            "message": "Recording initialization started"
        }),
    )
    .map_err(|e| e.to_string())?;

    #[cfg(not(target_os = "macos"))]
    let mic_device = resolve_mic_or_default(&app, mic_device_name.as_deref());

    let system_device = resolve_system_or_default(system_device_name.as_deref());

    #[cfg(target_os = "macos")]
    prepare_audio_for_recording(system_device.as_deref()).await?;

    #[cfg(target_os = "macos")]
    let mic_device = resolve_mic_or_default(&app, mic_device_name.as_deref());

    // Async-first approach for custom devices - no more blocking operations!
    info!("🚀 Starting async recording initialization with custom devices");

    // Create new recording manager
    let mut manager = RecordingManager::new();

    // Always ensure a meeting name is set so incremental saver initializes
    let effective_meeting_name = meeting_name.clone().unwrap_or_else(|| {
        let now = chrono::Local::now();
        format!("Meeting {}", now.format("%Y-%m-%d_%H-%M-%S"))
    });
    manager.set_meeting_name(Some(effective_meeting_name));

    // Set up error callback
    install_recording_error_callback(&manager, &app);

    // Start recording with specified devices
    manager
        .start_recording(&app, mic_device, system_device)
        .await
        .map_err(|error| map_recording_start_error(&app, error))?;

    // Take the device event receiver BEFORE storing manager globally.
    // A background task will process device events (hot-swap) without frontend polling.
    let device_event_receiver = manager.take_device_event_receiver();
    let session = manager.get_state().clone();

    // Store the manager globally to keep it alive
    {
        let mut global_manager = RECORDING_MANAGER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *global_manager = Some(manager);
    }

    // Spawn background device event processor (mic-disconnect fallback).
    // Windows follows the default devices instead (mic and loopback).
    #[cfg(target_os = "windows")]
    super::windows_device_follower::spawn(
        app.clone(),
        session,
        device_event_receiver,
        mic_device_name.clone(),
        system_device_name.clone(),
    );
    #[cfg(not(target_os = "windows"))]
    if let Some(receiver) = device_event_receiver {
        spawn_device_event_processor(app.clone(), receiver, session);
    }

    // Flip recording live + reset per-session flags (speech-detected latch,
    // mic-recovery budget). Shared with the other start path — see helper.
    finalize_recording_start();

    // Emit success event
    app.emit(
        "recording-started",
        serde_json::json!({
            "message": "Recording started with custom devices and parallel processing",
            "devices": [
                mic_device_name.unwrap_or_else(|| "Default Microphone".to_string()),
                system_device_name.unwrap_or_else(|| "Default System Audio".to_string())
            ],
            "workers": 3
        }),
    )
    .map_err(|e| e.to_string())?;

    drop(engine_lifecycle_guard);

    // Update tray menu to reflect recording state
    app.refresh_status_ui();

    info!("✅ Recording started with custom devices using async-first approach");

    Ok(())
}

/// Stop recording. "Stopped" means the audio is on disk: capture stops, the
/// writer drains its queue and commits, and `recording-stopped` follows. No
/// transcription is waited for (there is none during the recording), and the
/// final encode runs in the background (`recording-audio-finalized`).
pub async fn stop_recording(
    app: HostHandle,
    _args: RecordingArgs,
) -> Result<Option<SaveResult>, String> {
    stop_recording_with_reason(app, None, None).await
}

/// Stop because the computer sleeps or the session ends (issue #179). Same
/// path as a user stop; the meeting's `metadata.json` gets `ended_by` and
/// the stop event carries the cause.
pub async fn stop_recording_for_power(
    app: HostHandle,
    cause: super::power::InterruptCause,
    at: String,
) -> Result<Option<SaveResult>, String> {
    // The user may already be stopping (Stop and the lid in the same second).
    // Then that stop owns the writer; wait for it, so the machine does not
    // sleep before the audio is on disk. The caller's budget cuts this off.
    let deadline = std::time::Instant::now() + cause.budget();
    while IS_RECORDING_STOPPING.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    stop_recording_with_reason(app, Some(cause.message().to_string()), Some((cause, at))).await
}

/// A recording runs now (not awaiting; for the power handler's thread).
pub fn is_recording_now() -> bool {
    IS_RECORDING.load(Ordering::SeqCst)
}

async fn stop_recording_with_reason(
    app: HostHandle,
    reason: Option<String>,
    ended_by: Option<(super::power::InterruptCause, String)>,
) -> Result<Option<SaveResult>, String> {
    info!("🛑 Stopping recording");
    let stop_started = std::time::Instant::now();

    // Check if recording is active
    if !IS_RECORDING.load(Ordering::SeqCst) {
        info!("Recording was not active");
        return Ok(None);
    }

    // User Stop and an internal error can race. Only the guard's owner may
    // take the manager, drain the worker and emit the final stop event.
    let Some(_stopping_guard) = StoppingGuard::try_new() else {
        return Ok(None);
    };

    // Emit shutdown progress to frontend
    let _ = app.emit(
        "recording-shutdown-progress",
        serde_json::json!({
            "stage": "stopping_audio",
            "message": "Stopping audio capture...",
            "progress": 20
        }),
    );

    // Step 1: Stop audio capture immediately (no more new chunks)
    let manager_for_cleanup = {
        let mut global_manager = RECORDING_MANAGER.lock().unwrap_or_else(|e| e.into_inner());
        global_manager.take()
    };

    let mut manager_for_cleanup = manager_for_cleanup;
    if let Some(manager) = manager_for_cleanup.as_mut() {
        if let Err(e) = manager.stop_streams_and_force_flush().await {
            error!("❌ Failed to stop audio streams: {}", e);
            return Err(format!("Failed to stop audio streams: {}", e)); // _stopping_guard clears on return
        }
        info!("✅ Audio streams stopped - no more chunks will be created");
    } else {
        warn!("No recording manager found to stop");
    }

    // Clean up a transcript listener left by an older session, if any.
    if let Some(listener_id) = TRANSCRIPT_LISTENER_ID
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        app.unlisten(listener_id);
    }

    // Step 2: Wait for the writer to commit everything, write metadata.
    let _ = app.emit(
        "recording-shutdown-progress",
        serde_json::json!({
            "stage": "saving",
            "message": "Saving audio...",
            "progress": 60
        }),
    );

    let mut save_status = None;
    let (meeting_folder, meeting_name) = if let Some(manager) = manager_for_cleanup.as_mut() {
        if let Some((cause, at)) = &ended_by {
            manager.set_ended_by(cause.as_str(), at);
        }
        let meeting_folder = manager.get_meeting_folder();
        let meeting_name = manager.get_meeting_name();

        match tokio::time::timeout(
            tokio::time::Duration::from_secs(300), // 5 minutes max for file I/O
            manager.save_recording_only(&app),
        )
        .await
        {
            Ok(Ok(Some(saved))) => {
                info!(
                    "✅ Stop-to-saved: {} ms for {:.1}s of audio (status {})",
                    stop_started.elapsed().as_millis(),
                    saved.duration_seconds,
                    saved.status.as_str()
                );
                save_status = Some(saved);
            }
            Ok(Ok(None)) => info!("ℹ️ No audio was being written"),
            Ok(Err(e)) => {
                error!("❌ Saving the recording failed: {}", e);
                save_status = Some(SaveResult {
                    status: AudioSaveStatus::Failed,
                    message: KEPT_MESSAGE.to_string(),
                    meeting_folder: meeting_folder.clone(),
                    duration_seconds: 0.0,
                });
                let _ = app.emit(
                    "recording-storage-error",
                    serde_json::json!({ "message": format!("Lyden kunne ikke gemmes: {e}"), "kind": "other" }),
                );
            }
            Err(_) => {
                error!("⏱️ Saving the recording timed out after 5 minutes");
                save_status = Some(SaveResult {
                    status: AudioSaveStatus::Failed,
                    message: KEPT_MESSAGE.to_string(),
                    meeting_folder: meeting_folder.clone(),
                    duration_seconds: 0.0,
                });
                let _ = app.emit(
                    "recording-storage-error",
                    serde_json::json!({ "message": "Lyden kunne ikke gemmes: disken svarer ikke", "kind": "other" }),
                );
            }
        }

        (meeting_folder, meeting_name)
    } else {
        info!("ℹ️ No recording manager available for cleanup");
        (None, None)
    };

    // Set recording flag to false
    info!("🔍 Setting IS_RECORDING to false");
    IS_RECORDING.store(false, Ordering::SeqCst);
    // IS_RECORDING_STOPPING is cleared by _stopping_guard on scope exit.

    // Step 3: Metadata for the frontend, which saves the meeting to the database.
    let (folder_path_str, meeting_name_str) = match (&meeting_folder, &meeting_name) {
        (Some(path), Some(name)) => (Some(path.to_string_lossy().to_string()), Some(name.clone())),
        _ => (None, None),
    };

    let _ = app.emit(
        "recording-shutdown-progress",
        serde_json::json!({
            "stage": "complete",
            "message": "Recording stopped successfully",
            "progress": 100
        }),
    );

    // Emit final stop event with folder_path and meeting_name for frontend to save
    app.emit(
        "recording-stopped",
        serde_json::json!({
            "message": "Recording stopped - audio saved",
            "reason": reason,
            "ended_by": ended_by.as_ref().map(|(cause, _)| cause.as_str()),
            "folder_path": folder_path_str,
            "meeting_name": meeting_name_str,
            "audio_status": save_status.as_ref().map(|s| s.status),
            "audio_message": save_status.as_ref().map(|s| s.message.clone()),
        }),
    )
    .map_err(|e| e.to_string())?;

    // Update tray menu to reflect stopped state
    app.refresh_status_ui();

    info!(
        "🎉 Recording stopped in {} ms",
        stop_started.elapsed().as_millis()
    );
    Ok(save_status)
}

/// Block new recordings unless one runs. Both start commands hold the engine
/// lifecycle lock from their check to setting `IS_RECORDING`, so a start in
/// progress is either seen here or refused. `false`: a recording runs.
pub async fn block_recordings_if_idle() -> bool {
    let _engine_lifecycle_guard = super::common::acquire_engine_lifecycle_lock().await;
    if IS_RECORDING.load(Ordering::SeqCst) {
        return false;
    }
    RECORDINGS_BLOCKED.store(true, Ordering::SeqCst);
    true
}

/// Allow recordings again after [`block_recordings_if_idle`].
pub fn unblock_recordings() {
    RECORDINGS_BLOCKED.store(false, Ordering::SeqCst);
}

/// Check if recording is active
pub async fn is_recording() -> bool {
    IS_RECORDING.load(Ordering::SeqCst)
}

/// Get recording statistics
pub async fn get_transcription_status() -> TranscriptionStatus {
    TranscriptionStatus {
        chunks_in_queue: 0,
        is_processing: IS_RECORDING.load(Ordering::SeqCst),
        last_activity_ms: 0,
    }
}

/// Pause the current recording
pub async fn pause_recording(app: HostHandle) -> Result<(), String> {
    info!("Pausing recording");

    // Check if currently recording
    if !IS_RECORDING.load(Ordering::SeqCst) {
        return Err("No recording is currently active".to_string());
    }

    // Access the recording manager and pause it
    let manager_guard = RECORDING_MANAGER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(manager) = manager_guard.as_ref() {
        manager.pause_recording().map_err(|e| e.to_string())?;

        // Emit pause event to frontend
        app.emit(
            "recording-paused",
            serde_json::json!({
                "message": "Recording paused"
            }),
        )
        .map_err(|e| e.to_string())?;

        // Update tray menu to reflect paused state
        app.refresh_status_ui();

        info!("Recording paused successfully");
        Ok(())
    } else {
        Err("No recording manager found".to_string())
    }
}

/// Resume the current recording
pub async fn resume_recording(app: HostHandle) -> Result<(), String> {
    info!("Resuming recording");

    // Check if currently recording
    if !IS_RECORDING.load(Ordering::SeqCst) {
        return Err("No recording is currently active".to_string());
    }

    // Access the recording manager and resume it
    let manager_guard = RECORDING_MANAGER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(manager) = manager_guard.as_ref() {
        manager.resume_recording().map_err(|e| e.to_string())?;

        // Emit resume event to frontend
        app.emit(
            "recording-resumed",
            serde_json::json!({
                "message": "Recording resumed"
            }),
        )
        .map_err(|e| e.to_string())?;

        // Update tray menu to reflect resumed state
        app.refresh_status_ui();

        info!("Recording resumed successfully");
        Ok(())
    } else {
        Err("No recording manager found".to_string())
    }
}

/// Check if recording is currently paused
pub async fn is_recording_paused() -> bool {
    let manager_guard = RECORDING_MANAGER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(manager) = manager_guard.as_ref() {
        manager.is_paused()
    } else {
        false
    }
}

/// Get detailed recording state
pub async fn get_recording_state() -> serde_json::Value {
    let is_recording = IS_RECORDING.load(Ordering::SeqCst);
    let manager_guard = RECORDING_MANAGER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    if let Some(manager) = manager_guard.as_ref() {
        serde_json::json!({
            "is_recording": is_recording,
            "is_paused": manager.is_paused(),
            "is_active": manager.is_active(),
            "recording_duration": manager.get_recording_duration(),
            "active_duration": manager.get_active_recording_duration(),
            "total_pause_duration": manager.get_total_pause_duration(),
            "current_pause_duration": manager.get_current_pause_duration(),
            "storage_error": manager.storage_error()
        })
    } else {
        serde_json::json!({
            "is_recording": is_recording,
            "is_paused": false,
            "is_active": false,
            "recording_duration": null,
            "active_duration": null,
            "total_pause_duration": 0.0,
            "current_pause_duration": null,
            "storage_error": null
        })
    }
}

/// What a UI needs to draw a running recording, read in one go: at startup
/// (the app may open while a recording runs) and about five times a second
/// while it runs. Levels are the highest peak since the last call (0 to 1).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RecordingSnapshot {
    pub is_recording: bool,
    /// The stop has begun: the audio is being written to disk.
    pub is_stopping: bool,
    pub is_paused: bool,
    /// Recorded time without pauses, in seconds.
    pub active_seconds: f64,
    pub microphone: Option<String>,
    pub system: Option<String>,
    pub microphone_level: f32,
    pub system_level: f32,
    /// "Lyden gemmes ikke: disken er fuld" and the like.
    pub storage_error: Option<String>,
    pub meeting_name: Option<String>,
}

/// The current recording, for UIs (see [`RecordingSnapshot`]).
pub fn recording_snapshot() -> RecordingSnapshot {
    let is_recording = IS_RECORDING.load(Ordering::SeqCst);
    let is_stopping = IS_RECORDING_STOPPING.load(Ordering::SeqCst);
    let guard = RECORDING_MANAGER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(manager) = guard.as_ref() else {
        return RecordingSnapshot {
            is_recording,
            is_stopping,
            ..Default::default()
        };
    };
    let state = manager.get_state();
    let (microphone_level, system_level) = state.take_peaks();
    RecordingSnapshot {
        is_recording,
        is_stopping,
        is_paused: manager.is_paused(),
        active_seconds: manager.get_active_recording_duration().unwrap_or(0.0),
        microphone: state.get_microphone_device().map(|d| d.name.clone()),
        system: state.get_system_device().map(|d| d.name.clone()),
        microphone_level,
        system_level,
        storage_error: manager.storage_error(),
        meeting_name: manager.get_meeting_name(),
    }
}

/// The storage error of the current recording ("Lyden gemmes ikke: disken
/// er fuld"), for UIs and the recording indicator. `None` while the audio is
/// being saved normally or when nothing is recording.
pub fn current_storage_error() -> Option<String> {
    RECORDING_MANAGER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.storage_error())
}

/// Get the meeting folder path for the current recording
/// Returns the path if a meeting name was set and folder structure initialized
pub async fn get_meeting_folder_path() -> Result<Option<String>, String> {
    let manager_guard = RECORDING_MANAGER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(manager) = manager_guard.as_ref() {
        Ok(manager
            .get_meeting_folder()
            .map(|p| p.to_string_lossy().to_string()))
    } else {
        Ok(None)
    }
}

/// Get accumulated transcript segments from current recording session
/// Used for syncing frontend state after page reload during active recording
pub async fn get_transcript_history(
) -> Result<Vec<crate::audio::recording_saver::TranscriptSegment>, String> {
    let manager_guard = RECORDING_MANAGER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    if let Some(manager) = manager_guard.as_ref() {
        Ok(manager.get_transcript_segments())
    } else {
        Ok(Vec::new()) // No recording active, return empty
    }
}

/// Get meeting name from current recording session
/// Used for syncing frontend state after page reload during active recording
pub async fn get_recording_meeting_name() -> Result<Option<String>, String> {
    let manager_guard = RECORDING_MANAGER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    if let Some(manager) = manager_guard.as_ref() {
        Ok(manager.get_meeting_name())
    } else {
        Ok(None)
    }
}

// ============================================================================
// DEVICE MONITORING COMMANDS (AirPods/Bluetooth disconnect/reconnect support)
// ============================================================================

/// Get information about the active audio output device
/// Used to warn users about Bluetooth playback issues
pub async fn get_active_audio_output() -> Result<super::playback_monitor::AudioOutputInfo, String> {
    super::playback_monitor::get_active_audio_output()
        .await
        .map_err(|e| format!("Failed to get audio output info: {}", e))
}

// ============================================================================
// MIC HOT-SWAP (disconnect recovery)
// ============================================================================

// Guard against concurrent mic hot-swap tasks. Only used by the disconnect
// fallback path (trigger_mic_fallback_to_default) — the "chase the new
// default" auto-swap has been removed.
static MIC_SWAP_IN_PROGRESS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

// Bounded retry budget for the disconnect fallback (P1 #2). Counts COMPLETED
// failed attempts; MIC_SWAP_IN_PROGRESS still prevents overlapping swaps.
static MIC_FALLBACK_FAILED_ATTEMPTS: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);
const MAX_MIC_FALLBACK_ATTEMPTS: u32 = 3;

/// The recording goes on without its microphone since `start` (seconds into
/// it): tell the user, and keep it for the meeting.
pub(super) fn microphone_lost(
    app: &HostHandle,
    session: &super::RecordingState,
    device_name: &str,
    start: f64,
) {
    session.note_microphone_lost(start);
    if let Err(e) = app.emit(
        "mic-recovery-exhausted",
        serde_json::json!({ "device_name": device_name }),
    ) {
        warn!("Failed to emit mic-recovery-exhausted: {e}");
    }
}

#[cfg_attr(target_os = "windows", allow(dead_code))]
fn recorded_seconds(session: &super::RecordingState) -> f64 {
    session.get_active_recording_duration().unwrap_or(0.0)
}

/// Perform mic hot-swap using phased locking — never holds RECORDING_MANAGER during I/O
/// except the brief mic-stream stop in Phase 1.
/// If CPAL hangs during stream creation, only this task blocks; stop flow stays unblocked.
#[cfg_attr(target_os = "windows", allow(dead_code))]
async fn perform_mic_hot_swap_task(
    new_device_name: String,
    session: &Arc<super::RecordingState>,
    app: HostHandle,
) -> Result<(), String> {
    info!("[HOT_SWAP] Starting mic hot-swap to '{}'", new_device_name);

    match do_mic_swap(&new_device_name, session).await {
        Ok(()) => {
            info!("[HOT_SWAP] Mic switched to '{}'", new_device_name);
            let _ = app.emit(
                "mic-device-switched",
                serde_json::json!({
                    "device_name": new_device_name
                }),
            );
            Ok(())
        }
        Err(e) => {
            if !session_live(session) {
                return Err(e);
            }
            warn!("[HOT_SWAP] First attempt failed: {} — retrying in 500ms", e);
            tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

            match do_mic_swap(&new_device_name, session).await {
                Ok(()) => {
                    info!("[HOT_SWAP] Mic switched to '{}' on retry", new_device_name);
                    let _ = app.emit(
                        "mic-device-switched",
                        serde_json::json!({
                            "device_name": new_device_name
                        }),
                    );
                    Ok(())
                }
                Err(e) => {
                    error!("[HOT_SWAP] Mic swap failed after retry: {}", e);
                    if session_live(session) {
                        let _ = app.emit(
                            "mic-swap-failed",
                            serde_json::json!({
                                "error": e,
                                "device_name": new_device_name
                            }),
                        );
                    }
                    Err(e)
                }
            }
        }
    }
}

/// Phased mic swap — lock is never held during async I/O.
#[cfg_attr(target_os = "windows", allow(dead_code))]
async fn do_mic_swap(
    device_name: &str,
    session: &Arc<super::RecordingState>,
) -> Result<(), String> {
    // Phase 1: Lock briefly — verify identity, take old stream OUT (no teardown under lock)
    let old_mic = {
        let mut guard = RECORDING_MANAGER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let manager = guard
            .as_mut()
            .ok_or_else(|| "Recording manager not available".to_string())?;
        if !manager.is_recording() {
            return Err("Recording stopped — aborting mic hot-swap".to_string());
        }
        if !Arc::ptr_eq(manager.get_state(), session) {
            return Err("Session changed before hot-swap — aborting".to_string());
        }
        manager.take_mic_stream_for_swap()
    }; // lock released

    // Tear down the dead mic OUTSIDE the lock — cpal stop()/drop on a
    // disconnected BT device can stall on the CoreAudio HAL lock; doing it
    // under RECORDING_MANAGER would freeze stop_recording (deep-review #2).
    // Non-fatal: the replacement stream is created next regardless, so a
    // teardown error/stall on the already-dead device must not abort the swap.
    if let Some(s) = old_mic {
        if let Err(e) = s.stop() {
            warn!(
                "[HOT_SWAP] Failed to stop old mic stream (proceeding): {}",
                e
            );
        }
    }

    // Phase 2: Async I/O WITHOUT lock — may be slow, that's OK
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Build the AudioDevice directly from the name — the caller
    // (trigger_mic_fallback_to_default) already resolved it via
    // default_input_device(). Skipping list_audio_devices() here avoids a
    // full cpal enumeration on the exact BT-transition hot path where it's
    // known to hang 100+ s (see H2 in PR-175 review). The real device
    // validation happens inside AudioStream::create → get_device_and_config
    // which does a targeted host.input_devices() lookup by name.
    let device_arc = std::sync::Arc::new(super::AudioDevice::new(
        device_name.to_string(),
        super::DeviceType::Input,
    ));

    info!(
        "[HOT_SWAP] Creating new mic stream for '{}' (lock released)",
        device_name
    );
    let new_stream = super::stream::AudioStream::create(
        device_arc.clone(),
        session.clone(),
        super::recording_state::DeviceType::Microphone,
        None,
    )
    .await
    .map_err(|e| format!("Failed to create mic stream: {}", e))?;

    // Resolve the current default output OUTSIDE the lock — a CoreAudio stall here
    // must not block stop_recording (which needs RECORDING_MANAGER). (P1 #1)
    let system_name = default_output_device().ok().map(|d| d.name);

    // Phase 3: Lock briefly — install ONLY if still the same session
    {
        let mut guard = RECORDING_MANAGER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.as_mut() {
            Some(manager) if Arc::ptr_eq(manager.get_state(), session) => {
                manager.set_mic_stream_after_swap(new_stream, device_arc, system_name);
                info!("[HOT_SWAP] Mic hot-swap to '{}' completed", device_name);
            }
            Some(_) => {
                return Err(
                    "Session changed during hot-swap — discarding stale mic stream".to_string(),
                );
            }
            None => {
                return Err("Recording manager gone during hot-swap".to_string());
            }
        }
    } // lock released

    Ok(())
}

/// Background processor for device monitor events during a recording session.
///
/// The ONLY mid-recording mic switch that is allowed is the fallback from a
/// dead device to the system default, triggered by the device monitor's
/// DeviceDisconnected event. Any other device event is explicitly ignored —
/// recording stays on whatever device was picked at start time until the
/// meeting ends.
///
/// Rationale: auto-swapping to a freshly-connected BT device during recording
/// triggers a reliable hang inside cpal's stream creation on macOS. Locking
/// the device at start eliminates that hang and also makes the recording
/// session predictable.
///
/// The task stops automatically when the receiver is dropped (recording
/// ends / monitor stops).
#[cfg_attr(target_os = "windows", allow(dead_code))]
fn spawn_device_event_processor(
    app: HostHandle,
    mut receiver: tokio::sync::mpsc::UnboundedReceiver<DeviceEvent>,
    session: Arc<super::RecordingState>,
) {
    tokio::spawn(async move {
        info!("[DEVICE_EVENTS] Background event processor started");

        while let Some(event) = receiver.recv().await {
            // Skip if recording has stopped
            if !recording_live() {
                info!(
                    "[DEVICE_EVENTS] Recording stopped — ignoring event: {:?}",
                    event
                );
                continue;
            }

            match event {
                DeviceEvent::DeviceDisconnected {
                    ref device_name,
                    ref device_type,
                } => {
                    info!(
                        "[DEVICE_EVENTS] Device disconnected: '{}' ({:?})",
                        device_name, device_type
                    );
                    // The only automatic mid-recording mic change allowed:
                    // when the active microphone dies, fall back to the
                    // system default input. Triggered after the device
                    // monitor's polling threshold fires.
                    if matches!(device_type, DeviceMonitorType::Microphone) {
                        let name = device_name.clone();
                        let app_clone = app.clone();
                        let session = session.clone();
                        tokio::spawn(async move {
                            trigger_mic_fallback_to_default(app_clone, name, session).await;
                        });
                    }
                }
                DeviceEvent::DeviceReconnected {
                    ref device_name,
                    ref device_type,
                } => {
                    // Per product decision: once we have fallen back to the
                    // built-in mic we stay there for the rest of the meeting.
                    // This is intentional — just log and do nothing.
                    info!("[DEVICE_EVENTS] Device reconnected: '{}' ({:?}) — staying on current mic (fallback is sticky)", device_name, device_type);
                }
                DeviceEvent::DeviceListChanged => {
                    debug!("[DEVICE_EVENTS] Device list changed");
                }
            }
        }
        info!("[DEVICE_EVENTS] Background event processor stopped (channel closed)");
    });
}

/// Disconnect fallback: swap the active mic to the system default input
/// device. Triggered from the background device event processor after the
/// device monitor's polling threshold (3 × 2s) fires `DeviceDisconnected`
/// for the active microphone.
///
/// `disconnected_name` is the device that just died. We keep it to detect
/// the edge case where macOS hasn't yet updated the system default input
/// away from the dead device — we wait and retry in that case rather than
/// swapping back to the same broken device.
///
/// This function takes the MIC_SWAP_IN_PROGRESS guard itself; the caller
/// must NOT already hold it. If a swap is somehow already running this
/// returns immediately.
#[cfg_attr(target_os = "windows", allow(dead_code))]
async fn trigger_mic_fallback_to_default(
    app: HostHandle,
    disconnected_name: String,
    session: Arc<super::RecordingState>,
) {
    if !session_live(&session) {
        info!(
            "[MIC_FALLBACK] Not recording — skipping fallback for '{}'",
            disconnected_name
        );
        return;
    }

    if MIC_FALLBACK_FAILED_ATTEMPTS.load(Ordering::SeqCst) >= MAX_MIC_FALLBACK_ATTEMPTS {
        warn!(
            "[MIC_FALLBACK] {} failed attempts reached — giving up on '{}' (terminal event already announced)",
            MAX_MIC_FALLBACK_ATTEMPTS, disconnected_name
        );
        return;
    }

    if MIC_SWAP_IN_PROGRESS
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        info!(
            "[MIC_FALLBACK] Swap already in progress — skipping fallback for '{}'",
            disconnected_name
        );
        return;
    }

    // Guard that clears MIC_SWAP_IN_PROGRESS on any return path below so a
    // panic or early return can't leave the flag stuck.
    struct SwapGuard;
    impl Drop for SwapGuard {
        fn drop(&mut self) {
            MIC_SWAP_IN_PROGRESS.store(false, Ordering::SeqCst);
        }
    }
    let _guard = SwapGuard;

    info!(
        "[MIC_FALLBACK] Starting fallback from disconnected device '{}'",
        disconnected_name
    );

    // Let macOS finish swapping the system default input away from the dead
    // device. 150ms is enough in practice for the built-in mic to become the
    // default when an explicitly-selected BT device disconnects.
    tokio::time::sleep(tokio::time::Duration::from_millis(150)).await;

    // A Stop-A/Start-B during the sleep swapped our session out. Bail silently —
    // emitting or spending the recovery budget here would fire against B with
    // A's device. Covers the default_input_device() error branch below.
    if !session_live(&session) {
        info!(
            "[MIC_FALLBACK] Session no longer live after wait — aborting fallback for '{}'",
            disconnected_name
        );
        return;
    }

    // Query the current system default input. If it still reports the
    // disconnected device, back off once more and re-query — this handles
    // the edge case where the OS hasn't propagated the change yet.
    let fallback_name = match default_input_device() {
        Ok(dev) => dev.name,
        Err(e) => {
            error!("[MIC_FALLBACK] Failed to query default input device: {}", e);
            let _ = app.emit(
                "mic-swap-failed",
                serde_json::json!({
                    "error": format!("Failed to query default input: {}", e),
                    "device_name": disconnected_name,
                }),
            );
            let n = MIC_FALLBACK_FAILED_ATTEMPTS.fetch_add(1, Ordering::SeqCst) + 1;
            if n == MAX_MIC_FALLBACK_ATTEMPTS {
                microphone_lost(
                    &app,
                    &session,
                    &disconnected_name,
                    recorded_seconds(&session),
                );
            }
            return;
        }
    };

    let fallback_name = if fallback_name == disconnected_name {
        warn!(
            "[MIC_FALLBACK] Default input still reports disconnected device '{}' — retrying after 300ms",
            disconnected_name
        );
        tokio::time::sleep(tokio::time::Duration::from_millis(300)).await;
        if !session_live(&session) {
            info!("[MIC_FALLBACK] Session no longer live after retry wait — aborting fallback for '{}'", disconnected_name);
            return;
        }
        match default_input_device() {
            Ok(dev) if dev.name != disconnected_name => dev.name,
            Ok(dev) => {
                error!(
                    "[MIC_FALLBACK] Default input still '{}' after retry — aborting fallback",
                    dev.name
                );
                let _ = app.emit(
                    "mic-swap-failed",
                    serde_json::json!({
                        "error": "System default input still reports disconnected device after retry",
                        "device_name": disconnected_name,
                    }),
                );
                let n = MIC_FALLBACK_FAILED_ATTEMPTS.fetch_add(1, Ordering::SeqCst) + 1;
                if n == MAX_MIC_FALLBACK_ATTEMPTS {
                    microphone_lost(
                        &app,
                        &session,
                        &disconnected_name,
                        recorded_seconds(&session),
                    );
                }
                return;
            }
            Err(e) => {
                error!(
                    "[MIC_FALLBACK] Failed to re-query default input device: {}",
                    e
                );
                let _ = app.emit(
                    "mic-swap-failed",
                    serde_json::json!({
                        "error": format!("Failed to re-query default input: {}", e),
                        "device_name": disconnected_name,
                    }),
                );
                let n = MIC_FALLBACK_FAILED_ATTEMPTS.fetch_add(1, Ordering::SeqCst) + 1;
                if n == MAX_MIC_FALLBACK_ATTEMPTS {
                    microphone_lost(
                        &app,
                        &session,
                        &disconnected_name,
                        recorded_seconds(&session),
                    );
                }
                return;
            }
        }
    } else {
        fallback_name
    };

    info!(
        "[MIC_FALLBACK] Falling back '{}' → '{}'",
        disconnected_name, fallback_name
    );

    // macOS Core Audio pre-wake for the hot-swap path — before we call the
    // rebuild path (which internally calls `AudioDeviceStart` on the new
    // mic), play 150ms of digital silence through the current system
    // output device to force the Core Audio hardware unit out of its idle
    // power state. Without this, `AudioDeviceStart` can return `noErr` but
    // the IO proc will not fire for 10-30 seconds until some other audio
    // nudges the hardware awake — the "backend idle until you play YouTube"
    // symptom from earlier testing.
    //
    // `wake_audio_connection_for_swap` has a built-in fallback: if the
    // current system device name doesn't enumerate (e.g. the BT output just
    // disappeared), it plays through `default_output_device()` instead,
    // which on macOS will now be the built-in speakers — exactly the
    // hardware unit we want to wake for the fallback mic.
    //
    // Non-fatal: on error we log and proceed to the swap anyway. A failed
    // wake is strictly better than no wake.
    #[cfg(target_os = "macos")]
    {
        // Read from the captured session directly (no manager lock) — this
        // stays correct even if the global manager has since been swapped by
        // a Stop/Start of a different session.
        let sys_device_name = session.get_system_device().map(|d| d.name.clone());
        if let Some(name) = sys_device_name {
            match super::recording_manager::wake_audio_connection_for_swap(&name).await {
                Ok(()) => info!("[MIC_FALLBACK] Pre-swap audio wake completed"),
                Err(e) => warn!(
                    "[MIC_FALLBACK] Pre-swap audio wake failed: {} — proceeding anyway",
                    e
                ),
            }
        } else {
            log::debug!("[MIC_FALLBACK] No system device recorded — skipping pre-swap wake");
        }
    }

    // Stop may have started during the sleeps above — bail before touching
    // the (possibly already taken) manager.
    if !session_live(&session) {
        info!(
            "[MIC_FALLBACK] Recording stopping — aborting fallback for '{}'",
            disconnected_name
        );
        return;
    }

    // perform_mic_hot_swap_task performs its own retry-once logic on failure
    // and emits the mic-device-switched / mic-swap-failed events, so we can
    // just delegate here. It does NOT touch MIC_SWAP_IN_PROGRESS internally.
    match perform_mic_hot_swap_task(fallback_name.clone(), &session, app.clone()).await {
        Ok(()) => {
            info!(
                "[MIC_FALLBACK] Fallback complete: now recording via '{}'",
                fallback_name
            );
            MIC_FALLBACK_FAILED_ATTEMPTS.store(0, Ordering::SeqCst);
            session.note_microphone_back(recorded_seconds(&session));
        }
        Err(e) => {
            error!("[MIC_FALLBACK] Fallback swap failed: {}", e);
            if !session_live(&session) {
                return;
            }
            let n = MIC_FALLBACK_FAILED_ATTEMPTS.fetch_add(1, Ordering::SeqCst) + 1;
            if n == MAX_MIC_FALLBACK_ATTEMPTS {
                microphone_lost(
                    &app,
                    &session,
                    &disconnected_name,
                    recorded_seconds(&session),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::recording_state::AudioError;
    use super::*;
    use crate::{database::manager::DatabaseManager, host::AppHost};
    use std::path::PathBuf;

    static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[derive(Default)]
    struct EventHost {
        stopped: tokio::sync::Notify,
        events: Mutex<Vec<serde_json::Value>>,
    }

    impl AppHost for EventHost {
        fn emit_json(&self, event: &str, json: &str) -> Result<(), String> {
            if event == "recording-stopped" {
                self.events
                    .lock()
                    .unwrap()
                    .push(serde_json::from_str(json).unwrap());
                self.stopped.notify_one();
            }
            Ok(())
        }
        fn database(&self) -> Option<DatabaseManager> {
            None
        }
        fn app_data_dir(&self) -> Result<PathBuf, String> {
            Err("fake host".into())
        }
        fn listen(&self, _: &str, _: Box<dyn Fn(&str) + Send + Sync>) -> ListenerId {
            0
        }
        fn unlisten(&self, _: ListenerId) {}
        fn read_setting(&self, _: &str, _: &str) -> Result<Option<serde_json::Value>, String> {
            Ok(None)
        }
        fn write_setting(&self, _: &str, _: &str, _: serde_json::Value) -> Result<(), String> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn internal_error_stops_emit_reason_and_finish_teardown() {
        let _test_guard = TEST_LOCK.lock().await;
        let first_stop = StoppingGuard::try_new().unwrap();
        assert!(
            StoppingGuard::try_new().is_none(),
            "only one teardown may run at once"
        );
        drop(first_stop);
        for (recoverable, during_startup) in [(true, false), (false, false), (false, true)] {
            let startup_guard = super::super::common::acquire_engine_lifecycle_lock().await;
            let host = Arc::new(EventHost::default());
            let app: HostHandle = host.clone();
            let manager = RecordingManager::new();
            let state = manager.get_state().clone();
            state.start_recording().unwrap();
            install_recording_error_callback(&manager, &app);
            let mut manager = Some(manager);
            if !during_startup {
                *RECORDING_MANAGER.lock().unwrap() = manager.take();
                finalize_recording_start();
            }
            let error = if recoverable {
                AudioError::StreamFailed
            } else {
                AudioError::PermissionDenied
            };
            let count = if recoverable { 10 } else { 1 };
            for _ in 0..count {
                state.report_error(error.clone());
            }
            if during_startup {
                // Let the stop task run before the session becomes globally visible.
                tokio::task::yield_now().await;
                assert!(host.events.lock().unwrap().is_empty());
                *RECORDING_MANAGER.lock().unwrap() = manager.take();
                finalize_recording_start();
            }
            drop(startup_guard);
            tokio::time::timeout(std::time::Duration::from_secs(2), host.stopped.notified())
                .await
                .unwrap();
            assert!(!IS_RECORDING.load(Ordering::SeqCst));
            assert!(RECORDING_MANAGER.lock().unwrap().is_none());
            let events = host.events.lock().unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0]["reason"], error.user_message());
        }
    }

    #[tokio::test]
    async fn blocking_recordings_waits_for_a_running_one() {
        let _test_guard = TEST_LOCK.lock().await;
        IS_RECORDING.store(true, Ordering::SeqCst);
        assert!(!block_recordings_if_idle().await);
        assert!(!RECORDINGS_BLOCKED.load(Ordering::SeqCst));

        IS_RECORDING.store(false, Ordering::SeqCst);
        assert!(block_recordings_if_idle().await);
        assert!(RECORDINGS_BLOCKED.load(Ordering::SeqCst));

        unblock_recordings();
        assert!(!RECORDINGS_BLOCKED.load(Ordering::SeqCst));
    }
}
