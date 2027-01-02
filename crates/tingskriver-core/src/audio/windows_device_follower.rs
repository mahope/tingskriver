//! Windows: keep a recording on the current default devices.
//!
//! When the default microphone or output changes, or the device a stream is
//! bound to disappears (headset unplugged, Bluetooth drops), both the
//! microphone stream and the system-audio loopback stream are reopened on the
//! new device while the recording keeps running. When the headset comes back
//! and becomes the default again, the streams move back.
//!
//! While a stream is down, a silence keeper feeds zeros for it at real-time
//! pace so the mixed track and transcript timestamps keep their timeline.
//!
//! A stream is only moved away from a device that is still listed if the
//! stream itself fails: it reports an error, or the microphone delivers no
//! frames at all for 2 s. A muted or quiet microphone keeps delivering frames
//! (of zeros) and is never switched away from.
//!
//! Decisions live in `device_follow` (platform independent, unit tested);
//! this module wires them to IMMNotificationClient, cpal/WASAPI and the
//! recording manager. macOS/Linux keep the upstream device monitor behaviour.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::host::{HostExt, HostHandle};
use cpal::traits::{DeviceTrait, HostTrait};
use log::{debug, error, info, warn};
use tokio::sync::mpsc;

use super::device_follow::{
    describe_switch, failure_notice, silence_samples_due, DeviceFollower, DeviceSnapshot,
    DeviceSource, FailureNotice, MicChange, MicCheck, MicOutage, MicWatchdog, StreamFailure,
    StreamKind, SwitchAction, SwitchReason, FAILED_RETRY_AFTER,
};
use super::device_monitor::DeviceEvent;
use super::recording_commands::{session_live, RECORDING_MANAGER};
use super::recording_state::{AudioChunk, DeviceType as RecordingDeviceType, RecordingState};
use super::render_follow::{RenderSelector, MAX_SWITCH_GAP, POLL_INTERVAL as RENDER_POLL_INTERVAL};
use super::stream::AudioStream;
use super::windows_endpoint_notifier::{EndpointEvent, EndpointNotifier};
use super::windows_render_sessions;
use super::{AudioDevice, DeviceType};

/// Wait for the burst of notifications that one plug/unplug produces to
/// settle before acting on it.
const DEBOUNCE: Duration = Duration::from_millis(250);
/// Safety net: re-check devices this often even without notifications.
const HEARTBEAT: Duration = Duration::from_secs(5);
/// Upper bound for opening a stream on the new device.
const STREAM_OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// The pipeline runs at 48 kHz; capture resamples to it.
const PIPELINE_SAMPLE_RATE: u32 = 48_000;
const KEEPER_TICK: Duration = Duration::from_millis(50);
/// How often the running streams are checked for errors and missing frames.
const HEALTH_CHECK: Duration = Duration::from_millis(250);
/// Upper bound for stopping the old stream. Stopping a WASAPI stream whose
/// device just vanished can block for many seconds; the new stream must not
/// wait for it (the stop keeps running on its own thread).
const STREAM_STOP_TIMEOUT: Duration = Duration::from_millis(500);

/// Chunk ids for synthetic silence, far away from capture ids and from the
/// pipeline's flush sentinels (>= u64::MAX - 10).
static SILENCE_CHUNK_ID: AtomicU64 = AtomicU64::new(1 << 62);

/// WASAPI view of the devices (what cpal will open).
struct WasapiDevices;

impl DeviceSource for WasapiDevices {
    fn snapshot(&self, kind: StreamKind) -> Result<DeviceSnapshot, String> {
        let host = cpal::host_from_id(cpal::HostId::Wasapi).map_err(|e| e.to_string())?;
        let (default, devices) = match kind {
            StreamKind::Microphone => (
                host.default_input_device(),
                host.input_devices()
                    .map_err(|e| e.to_string())?
                    .collect::<Vec<_>>(),
            ),
            StreamKind::System => (
                host.default_output_device(),
                host.output_devices()
                    .map_err(|e| e.to_string())?
                    .collect::<Vec<_>>(),
            ),
        };
        Ok(DeviceSnapshot {
            default_name: default.and_then(|d| d.name().ok()),
            present: devices.iter().filter_map(|d| d.name().ok()).collect(),
        })
    }
}

fn recording_device_type(kind: StreamKind) -> RecordingDeviceType {
    match kind {
        StreamKind::Microphone => RecordingDeviceType::Microphone,
        StreamKind::System => RecordingDeviceType::System,
    }
}

/// Feeds silence for a stream that is down, at real-time pace.
struct SilenceKeeper {
    stop: Arc<AtomicBool>,
    started: Instant,
}

impl SilenceKeeper {
    fn start(kind: StreamKind, session: Arc<RecordingState>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        let stop_flag = stop.clone();
        tokio::spawn(async move {
            let mut emitted: u64 = 0;
            let mut ticker = tokio::time::interval(KEEPER_TICK);
            loop {
                ticker.tick().await;
                // Stop as soon as Stop takes the manager, so no silence is
                // fed into the pipeline after its final flush.
                if stop_flag.load(Ordering::SeqCst) || !session_live(&session) {
                    break;
                }
                let due = silence_samples_due(started.elapsed(), emitted, PIPELINE_SAMPLE_RATE);
                if due == 0 {
                    continue;
                }
                let chunk = AudioChunk {
                    data: vec![0.0; due as usize],
                    sample_rate: PIPELINE_SAMPLE_RATE,
                    timestamp: session.get_recording_duration().unwrap_or(0.0),
                    chunk_id: SILENCE_CHUNK_ID.fetch_add(1, Ordering::SeqCst),
                    device_type: recording_device_type(kind),
                };
                if let Err(e) = session.send_audio_chunk(chunk) {
                    debug!("[DEVICE_FOLLOW] Silence keeper for {} stopped: {}", kind, e);
                    break;
                }
                emitted += due;
            }
        });
        Self { stop, started }
    }

    /// Stop feeding silence; returns how long the stream was down.
    fn stop(self) -> Duration {
        self.stop.store(true, Ordering::SeqCst);
        self.started.elapsed()
    }
}

/// Take the stream of `kind` out of the manager (if this session is still
/// current) and stop it outside the lock.
async fn tear_down(kind: StreamKind, session: &Arc<RecordingState>) -> Result<(), String> {
    let old = {
        let mut guard = RECORDING_MANAGER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let manager = guard.as_mut().ok_or("Recording manager not available")?;
        if !Arc::ptr_eq(manager.get_state(), session) {
            return Err("Session changed".to_string());
        }
        match kind {
            StreamKind::Microphone => manager.take_mic_stream_for_swap(),
            StreamKind::System => manager.take_system_stream_for_swap(),
        }
    };
    if let Some(stream) = old {
        stop_old_stream(kind, stream).await;
    }
    Ok(())
}

/// Stop a stream that has been taken out of the manager.
async fn stop_old_stream(kind: StreamKind, stream: AudioStream) {
    let dropped = stream.dropped_generation_chunks.clone();
    // cpal stop/drop on a removed device can block for many seconds
    // (Bluetooth and USB headsets). Give it a moment, then carry on
    // without it: the blocking thread finishes the stop by itself.
    let stopping = tokio::task::spawn_blocking(move || stream.stop());
    match tokio::time::timeout(STREAM_STOP_TIMEOUT, stopping).await {
        Ok(Ok(Err(e))) => warn!(
            "[DEVICE_FOLLOW] Stopping old {} stream failed (ignored): {}",
            kind, e
        ),
        Ok(Err(e)) => warn!(
            "[DEVICE_FOLLOW] Stopping old {} stream panicked (ignored): {}",
            kind, e
        ),
        Ok(Ok(Ok(()))) => {}
        Err(_) => warn!(
            "[DEVICE_FOLLOW] Stopping old {} stream took over {:?}; continuing without waiting",
            kind, STREAM_STOP_TIMEOUT
        ),
    }
    if kind == StreamKind::System {
        info!("[DEVICE_FOLLOW] Old system stream stop wait finished: dropped_chunks={} (more may follow after a stop timeout)", dropped.load(Ordering::Relaxed));
    }
}

/// Open a stream of `kind` on `device_name` without installing it.
async fn create_stream(
    kind: StreamKind,
    device_name: &str,
    session: &Arc<RecordingState>,
) -> Result<(AudioStream, Arc<AudioDevice>), String> {
    let device = Arc::new(AudioDevice::new(
        device_name.to_string(),
        match kind {
            StreamKind::Microphone => DeviceType::Input,
            StreamKind::System => DeviceType::Output,
        },
    ));

    // AudioStream::create has no await point that yields: cpal enumerates,
    // configures and starts the WASAPI stream synchronously. Run it on a
    // blocking thread so the timeout can actually fire and the follower loop
    // (silence ticks, notifications) keeps running while a device hangs.
    let handle = tokio::runtime::Handle::current();
    let create_device = device.clone();
    let create_session = session.clone();
    let device_type = recording_device_type(kind);
    let opening = tokio::task::spawn_blocking(move || {
        handle.block_on(AudioStream::create(
            create_device,
            create_session,
            device_type,
            None,
        ))
    });
    let stream = tokio::time::timeout(STREAM_OPEN_TIMEOUT, opening)
        .await
        .map_err(|_| format!("opening stream timed out after {:?}", STREAM_OPEN_TIMEOUT))?
        .map_err(|e| format!("opening stream panicked: {}", e))?
        .map_err(|e| format!("failed to open stream: {}", e))?;
    Ok((stream, device))
}

/// Move the system-audio loopback to `device_name` while the old loopback
/// keeps running: the new stream is opened first, then swapped in, and only
/// then is the old one stopped. If the new stream cannot be opened the old
/// one is untouched. Returns the stretch during which no stream was
/// installed (the swap under the manager lock, normally microseconds).
async fn swap_system_open_first(
    device_name: &str,
    session: &Arc<RecordingState>,
) -> Result<Duration, String> {
    let (stream, device) = create_stream(StreamKind::System, device_name, session).await?;
    let swapped = {
        let mut guard = RECORDING_MANAGER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.as_mut() {
            Some(manager) if Arc::ptr_eq(manager.get_state(), session) => {
                let started = Instant::now();
                let old = manager.take_system_stream_for_swap();
                manager.set_system_stream_after_swap(stream, device);
                Ok((old, started.elapsed()))
            }
            _ => Err(stream),
        }
    };
    match swapped {
        Ok((old, gap)) => {
            if let Some(old) = old {
                stop_old_stream(StreamKind::System, old).await;
            }
            Ok(gap)
        }
        Err(stream) => {
            let _ = tokio::task::spawn_blocking(move || stream.stop()).await;
            Err("Session changed while opening stream".to_string())
        }
    }
}

/// Open `kind` on `device_name` and install it in the manager.
async fn open_on(
    kind: StreamKind,
    device_name: &str,
    session: &Arc<RecordingState>,
) -> Result<(), String> {
    let (stream, device) = create_stream(kind, device_name, session).await?;

    let rejected = {
        let mut guard = RECORDING_MANAGER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.as_mut() {
            Some(manager) if Arc::ptr_eq(manager.get_state(), session) => {
                match kind {
                    StreamKind::Microphone => {
                        let system_name = session.get_system_device().map(|d| d.name.clone());
                        manager.set_mic_stream_after_swap(stream, device, system_name);
                    }
                    StreamKind::System => manager.set_system_stream_after_swap(stream, device),
                }
                None
            }
            _ => Some(stream),
        }
    };
    if let Some(stream) = rejected {
        let _ = tokio::task::spawn_blocking(move || stream.stop()).await;
        return Err("Session changed while opening stream".to_string());
    }
    Ok(())
}

struct Follower {
    app: HostHandle,
    session: Arc<RecordingState>,
    follower: DeviceFollower,
    keepers: HashMap<StreamKind, SilenceKeeper>,
    /// When a device was excluded after its stream failed, per kind.
    failed_since: HashMap<StreamKind, Instant>,
    /// Fails the microphone over when it delivers no frames; ignores mute.
    mic_watchdog: MicWatchdog,
    /// Tells when the recording goes on without a microphone.
    mic_outage: MicOutage,
    /// Confirms which output device another process plays to.
    render: RenderSelector,
    /// The user picked the system-audio device: playback is not followed.
    system_pinned: bool,
    /// The playback device changed and the loopback has not moved yet. The
    /// move back to the default (reason "default device changed") then also
    /// opens the new loopback first.
    playback_move_pending: bool,
}

impl Follower {
    /// Poll which output devices another process plays to (once per
    /// `RENDER_POLL_INTERVAL`) and tell the follower. Returns true if the
    /// loopback should be re-evaluated now.
    async fn poll_playback(&mut self) -> bool {
        if self.system_pinned {
            return false;
        }
        let observation = match tokio::task::spawn_blocking(windows_render_sessions::poll).await {
            Ok(Ok(obs)) => obs,
            Ok(Err(e)) => {
                debug!("[DEVICE_FOLLOW] Playback poll failed: {}", e);
                return false;
            }
            Err(e) => {
                warn!("[DEVICE_FOLLOW] Playback poll panicked: {}", e);
                return false;
            }
        };
        let previous = self.follower.playback_device().map(str::to_string);
        let wanted = self.render.observe(&observation).map(str::to_string);
        if !self.follower.set_playback_device(wanted.as_deref()) {
            return false;
        }
        self.playback_move_pending = true;
        info!(
            "[DEVICE_FOLLOW] Playback: {} -> {} (Windows default: {}, playing: {})",
            previous.as_deref().unwrap_or("<default>"),
            wanted.as_deref().unwrap_or("<default>"),
            observation.default.as_deref().unwrap_or("<none>"),
            if observation.active.is_empty() {
                "<nothing>".to_string()
            } else {
                observation.active.join(", ")
            }
        );
        true
    }

    async fn evaluate(&mut self) -> Option<Duration> {
        let snapshot_follower = self.follower.clone();
        let eval =
            match tokio::task::spawn_blocking(move || snapshot_follower.evaluate(&WasapiDevices))
                .await
            {
                Ok(eval) => eval,
                Err(e) => {
                    error!("[DEVICE_FOLLOW] Device evaluation panicked: {}", e);
                    return Some(Duration::from_secs(1));
                }
            };

        let mut next: Option<Duration> = if eval.retry {
            Some(Duration::from_millis(500))
        } else {
            None
        };

        for (kind, device) in &eval.lost {
            if *kind == StreamKind::System {
                self.render.reset();
                self.follower.set_playback_device(None);
                self.playback_move_pending = false;
            }
            if self.follower.active(*kind).is_none() {
                continue;
            }
            warn!(
                "[DEVICE_FOLLOW] {} device '{}' is gone and Windows has no replacement yet; filling with silence",
                kind,
                device.as_deref().unwrap_or("<none>")
            );
            let session = self.session.clone();
            self.keepers
                .entry(*kind)
                .or_insert_with(|| SilenceKeeper::start(*kind, session));
            if let Err(e) = tear_down(*kind, &self.session).await {
                debug!("[DEVICE_FOLLOW] Tear-down skipped: {}", e);
                return None;
            }
            self.follower.stream_lost(*kind);
        }

        for action in eval.switches {
            if !session_live(&self.session) {
                return None;
            }
            if let Some(delay) = self.switch(action).await {
                next = Some(next.map_or(delay, |n| n.min(delay)));
            }
        }
        next
    }

    /// Perform one switch. Returns a retry delay if it failed.
    async fn switch(&mut self, action: SwitchAction) -> Option<Duration> {
        let kind = action.kind;
        if kind == StreamKind::System && action.reason == SwitchReason::ActiveDisappeared {
            self.render.reset();
            self.follower.set_playback_device(None);
            self.playback_move_pending = false;
        }
        info!(
            "[DEVICE_FOLLOW] Switching {}: '{}' -> '{}' ({})",
            kind,
            action.from.as_deref().unwrap_or("<none>"),
            action.to,
            action.reason
        );
        let started = Instant::now();
        // Fill the gap with silence: right away if the old device is already
        // gone, otherwise once the still-working old stream has been stopped.
        // Audio between the device vanishing and this evaluation (debounce
        // plus enumeration, a few hundred ms) is not filled.
        let old_stream_dead = matches!(
            action.reason,
            SwitchReason::ActiveDisappeared
                | SwitchReason::StreamMissing
                | SwitchReason::StreamError
                | SwitchReason::NoFrames
        );
        if old_stream_dead {
            self.ensure_keeper(kind);
        }
        // Following the playback device: the old loopback still works (it
        // just hears nothing), so open the new one first and keep the old
        // one until the new one is in place. Nothing is lost in between.
        let open_first = kind == StreamKind::System
            && (action.reason == SwitchReason::PlaybackFollowed
                || (self.playback_move_pending && action.reason == SwitchReason::DefaultChanged))
            && self.follower.active(kind).is_some();
        if kind == StreamKind::System {
            self.playback_move_pending = false;
        }
        let mut open_first_gap = None;
        let result = if open_first {
            swap_system_open_first(&action.to, &self.session)
                .await
                .map(|gap| open_first_gap = Some(gap))
        } else {
            match tear_down(kind, &self.session).await {
                Ok(()) => {
                    self.ensure_keeper(kind);
                    open_on(kind, &action.to, &self.session).await
                }
                Err(e) => Err(e),
            }
        };

        match result {
            Ok(()) => {
                let gap = match open_first_gap {
                    Some(gap) => gap,
                    None => self
                        .keepers
                        .remove(&kind)
                        .map(SilenceKeeper::stop)
                        .unwrap_or_else(|| started.elapsed()),
                };
                // A new microphone stream is judged on its own frames.
                self.mic_watchdog.swap_succeeded(
                    &mut self.follower,
                    kind,
                    &action.to,
                    &*self.session,
                    Instant::now(),
                );
                // An error the old stream reported while it was torn down
                // says nothing about the new one.
                let _ = self.session.take_stream_error(&recording_device_type(kind));
                // Errors reported by the stream that died must not add up to
                // the "too many errors" stop over a long meeting.
                self.session.clear_recoverable_errors();
                if open_first {
                    info!(
                        "[DEVICE_FOLLOW] {} moved '{}' -> '{}' ({}): new loopback opened before the old one was stopped, gap {} ms, took {} ms",
                        kind,
                        action.from.as_deref().unwrap_or("<none>"),
                        action.to,
                        action.reason,
                        gap.as_millis(),
                        started.elapsed().as_millis()
                    );
                    if gap > MAX_SWITCH_GAP {
                        warn!(
                            "[DEVICE_FOLLOW] {} gap {} ms is over the {} ms limit",
                            kind,
                            gap.as_millis(),
                            MAX_SWITCH_GAP.as_millis()
                        );
                    }
                } else {
                    info!("[DEVICE_FOLLOW] {}", describe_switch(&action, gap, Ok(())));
                }
                let event = match kind {
                    StreamKind::Microphone => "mic-device-switched",
                    StreamKind::System => "system-device-switched",
                };
                let _ = self.app.emit(
                    event,
                    serde_json::json!({
                        "device_name": action.to,
                        "previous_device_name": action.from,
                        "reason": action.reason.to_string(),
                        "gap_ms": gap.as_millis() as u64,
                    }),
                );
                None
            }
            Err(e) if open_first && self.follower.active(kind).is_some() => {
                // The old loopback was never touched and keeps running.
                let delay = self.follower.target_open_failed(kind, &action.to);
                self.failed_since.insert(kind, Instant::now());
                warn!(
                    "[DEVICE_FOLLOW] {}; keeping the old loopback, retrying in {:?}",
                    describe_switch(&action, started.elapsed(), Err(e.as_str())),
                    delay
                );
                Some(delay)
            }
            Err(e) => {
                let delay = self.follower.swap_failed(kind);
                error!(
                    "[DEVICE_FOLLOW] {}; still filling with silence, retrying in {:?}",
                    describe_switch(&action, started.elapsed(), Err(e.as_str())),
                    delay
                );
                // Tell the user (the UI only listens for the microphone; a
                // system-audio failure is in the log).
                if kind == StreamKind::Microphone {
                    let device_name = action.from.as_deref().unwrap_or(&action.to);
                    match failure_notice(self.follower.failures(kind)) {
                        FailureNotice::SwapFailed => {
                            let _ = self.app.emit(
                                "mic-swap-failed",
                                serde_json::json!({
                                    "error": format!("could not open '{}': {}", action.to, e),
                                    "device_name": device_name,
                                }),
                            );
                        }
                        FailureNotice::None => {}
                    }
                }
                Some(delay)
            }
        }
    }

    fn ensure_keeper(&mut self, kind: StreamKind) {
        let session = self.session.clone();
        self.keepers
            .entry(kind)
            .or_insert_with(|| SilenceKeeper::start(kind, session));
    }

    /// Check the running streams for real failures: a reported stream error,
    /// or a microphone that delivers no frames at all. Silent frames (mute)
    /// are logged and ignored. Also lets failed devices be tried again after
    /// a while. Returns true if an evaluation should run now.
    fn check_streams(&mut self) -> bool {
        let mut evaluate = false;

        for kind in self.follower.kinds() {
            if let Some(since) = self.failed_since.get(&kind) {
                if since.elapsed() >= FAILED_RETRY_AFTER {
                    info!(
                        "[DEVICE_FOLLOW] Trying failed {} device again after {} s",
                        kind,
                        FAILED_RETRY_AFTER.as_secs()
                    );
                    self.clear_failed(kind);
                    evaluate = true;
                }
            }

            if let Some(device) = self.session.take_stream_error(&recording_device_type(kind)) {
                if self
                    .follower
                    .stream_failed(kind, &device, StreamFailure::Error)
                {
                    warn!(
                        "[DEVICE_FOLLOW] {} stream on '{}' reported an error -> failover",
                        kind, device
                    );
                    self.failed_since.insert(kind, Instant::now());
                    evaluate = true;
                } else {
                    debug!(
                        "[DEVICE_FOLLOW] Error from old {} stream on '{}' ignored (not the active stream)",
                        kind, device
                    );
                }
            }
        }

        // Only the microphone: WASAPI loopback legitimately delivers no
        // frames while nothing is playing.
        match self
            .mic_watchdog
            .check(&mut self.follower, &*self.session, Instant::now())
        {
            MicCheck::Failover {
                device,
                since_frame,
            } => {
                warn!(
                    "[DEVICE_FOLLOW] Microphone '{}' delivered no frames for {} ms -> failover",
                    device,
                    since_frame.as_millis()
                );
                self.failed_since
                    .insert(StreamKind::Microphone, Instant::now());
                evaluate = true;
            }
            MicCheck::SilenceStarted { device, silent_for } => {
                info!(
                    "[DEVICE_FOLLOW] Microphone '{}' delivers only silent frames for {} ms (muted or quiet); silent frames ignored, no switch",
                    device,
                    silent_for.as_millis()
                );
            }
            MicCheck::SoundResumed { device } => {
                info!(
                    "[DEVICE_FOLLOW] Microphone '{}' delivers sound again",
                    device
                );
            }
            MicCheck::Quiet => {}
        }
        evaluate
    }

    /// Tell the user when the recording goes on without the microphone, and
    /// note for the meeting when that began and ended.
    fn check_microphone_outage(&mut self) {
        let at = self.session.get_active_recording_duration().unwrap_or(0.0);
        let active = self.follower.active(StreamKind::Microphone);
        match self.mic_outage.check(active, Instant::now(), at) {
            Some(MicChange::Lost { device, start }) => {
                warn!("[DEVICE_FOLLOW] No microphone records any more; going on without it");
                super::recording_commands::microphone_lost(
                    &self.app,
                    &self.session,
                    &device,
                    start,
                );
            }
            // `mic-device-switched` has already told the user.
            Some(MicChange::Back) => self.session.note_microphone_back(at),
            None => {}
        }
    }

    fn clear_failed(&mut self, kind: StreamKind) {
        self.follower.clear_failed(kind);
        self.failed_since.remove(&kind);
    }

    fn stop_keepers(&mut self) {
        for (kind, keeper) in self.keepers.drain() {
            debug!(
                "[DEVICE_FOLLOW] Stopping silence keeper for {} after {:?}",
                kind,
                keeper.stop()
            );
        }
    }
}

/// Resolve whether the user explicitly picked a device (`Some(name)`) or
/// follows the default (`None`). A requested device that is the current
/// default counts as following the default.
fn preferred_device(requested: Option<&str>, current_default: Option<&str>) -> Option<String> {
    let requested = requested?;
    let name = super::parse_audio_device(requested)
        .map(|d| d.name)
        .unwrap_or_else(|_| requested.to_string());
    if Some(name.as_str()) == current_default {
        None
    } else {
        Some(name)
    }
}

/// Start following the default devices for the recording `session`.
///
/// `requested_mic` / `requested_system`: what the user asked for (`None` =
/// default). `monitor_events`: the upstream polling monitor's events; on
/// Windows they only serve as an extra trigger to re-check devices.
pub fn spawn(
    app: HostHandle,
    session: Arc<RecordingState>,
    monitor_events: Option<mpsc::UnboundedReceiver<DeviceEvent>>,
    requested_mic: Option<String>,
    requested_system: Option<String>,
) {
    tokio::spawn(async move {
        let (tx, mut rx) = mpsc::unbounded_channel::<EndpointEvent>();
        let notifier = match tokio::task::spawn_blocking(move || EndpointNotifier::start(tx)).await
        {
            Ok(Ok(n)) => Some(n),
            Ok(Err(e)) => {
                warn!(
                    "[DEVICE_FOLLOW] No endpoint notifications ({}); relying on polling",
                    e
                );
                None
            }
            Err(e) => {
                warn!(
                    "[DEVICE_FOLLOW] Notifier start panicked ({}); relying on polling",
                    e
                );
                None
            }
        };

        let defaults = tokio::task::spawn_blocking(|| {
            (
                WasapiDevices
                    .snapshot(StreamKind::Microphone)
                    .ok()
                    .and_then(|s| s.default_name),
                WasapiDevices
                    .snapshot(StreamKind::System)
                    .ok()
                    .and_then(|s| s.default_name),
            )
        })
        .await
        .unwrap_or((None, None));

        let mic_active = session.get_microphone_device().map(|d| d.name.clone());
        let system_active = session.get_system_device().map(|d| d.name.clone());
        let mic_preferred = preferred_device(requested_mic.as_deref(), defaults.0.as_deref());
        let system_preferred = preferred_device(requested_system.as_deref(), defaults.1.as_deref());
        let system_preferred_pinned = system_preferred.is_some();
        info!(
            "[DEVICE_FOLLOW] Started: mic '{}' ({}), system audio '{}' ({})",
            mic_active.as_deref().unwrap_or("<none>"),
            mic_preferred
                .as_deref()
                .map_or("follows default".to_string(), |p| format!(
                    "pinned to '{}'",
                    p
                )),
            system_active.as_deref().unwrap_or("<none>"),
            system_preferred
                .as_deref()
                .map_or("follows default".to_string(), |p| format!(
                    "pinned to '{}'",
                    p
                )),
        );

        let mut state = Follower {
            app,
            session: session.clone(),
            // A recording without a mic (none available at start) still
            // tracks the mic, so one is picked up when it appears.
            follower: DeviceFollower::new(
                true,
                mic_preferred,
                mic_active,
                true,
                system_preferred,
                system_active,
            ),
            keepers: HashMap::new(),
            failed_since: HashMap::new(),
            mic_watchdog: MicWatchdog::new(Instant::now()),
            mic_outage: MicOutage::default(),
            render: RenderSelector::new(),
            system_pinned: system_preferred_pinned,
            playback_move_pending: false,
        };
        let mut monitor_events = monitor_events;
        let mut notifier_alive = notifier.is_some();
        // Check once right away: a system stream that failed to open at start
        // is opened here.
        let mut check_at = Some(tokio::time::Instant::now());
        // We are spawned just before the recording is flagged live.
        let spawned_at = Instant::now();
        let mut seen_live = false;
        let mut health_tick = tokio::time::interval(HEALTH_CHECK);
        health_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut render_tick = tokio::time::interval(RENDER_POLL_INTERVAL);
        render_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The health tick wakes the loop often, so the heartbeat deadline
        // must outlive an iteration.
        let mut next_heartbeat = tokio::time::Instant::now() + HEARTBEAT;

        loop {
            if session_live(&session) {
                if !seen_live {
                    // Frames are only counted while recording; start the
                    // no-frames clock now.
                    state.mic_watchdog.start_clock(Instant::now());
                }
                seen_live = true;
            } else if seen_live || spawned_at.elapsed() > Duration::from_secs(10) {
                break;
            } else {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            let wake = check_at.unwrap_or(next_heartbeat);
            tokio::select! {
                event = rx.recv(), if notifier_alive => {
                    match event {
                        Some(event) => {
                            info!("[DEVICE_FOLLOW] Windows endpoint event: {:?}", event);
                            // Windows says something changed: a failed device
                            // may work again (headset reconnected).
                            for kind in state.follower.kinds() {
                                state.clear_failed(kind);
                            }
                            let at = tokio::time::Instant::now() + DEBOUNCE;
                            check_at = Some(check_at.map_or(at, |c| c.min(at)));
                        }
                        None => {
                            warn!("[DEVICE_FOLLOW] Endpoint notifications ended; relying on polling");
                            notifier_alive = false;
                        }
                    }
                }
                event = async {
                    match monitor_events.as_mut() {
                        Some(events) => events.recv().await,
                        None => std::future::pending().await,
                    }
                }, if monitor_events.is_some() => {
                    match event {
                        Some(event) => {
                            debug!("[DEVICE_FOLLOW] Device monitor event: {:?}", event);
                            let at = tokio::time::Instant::now() + DEBOUNCE;
                            check_at = Some(check_at.map_or(at, |c| c.min(at)));
                        }
                        None => monitor_events = None,
                    }
                }
                _ = health_tick.tick() => {
                    state.check_microphone_outage();
                    if state.check_streams() {
                        check_at = Some(tokio::time::Instant::now());
                    }
                }
                _ = render_tick.tick() => {
                    if state.poll_playback().await {
                        check_at = Some(tokio::time::Instant::now());
                    }
                }
                _ = tokio::time::sleep_until(wake) => {
                    check_at = None;
                    next_heartbeat = tokio::time::Instant::now() + HEARTBEAT;
                    if !session_live(&session) {
                        break;
                    }
                    if let Some(delay) = state.evaluate().await {
                        check_at = Some(tokio::time::Instant::now() + delay);
                    }
                }
            }
        }

        state.stop_keepers();
        drop(notifier);
        info!("[DEVICE_FOLLOW] Stopped (recording ended)");
    });
}
