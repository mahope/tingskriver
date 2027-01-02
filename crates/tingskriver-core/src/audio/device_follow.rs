//! Platform-independent decision logic for following the OS default audio
//! devices during a recording (used by the Windows hot-swap follower).
//!
//! Everything here is plain `std` so it can be unit tested without audio
//! hardware: a [`DeviceSource`] reports which devices exist and which ones are
//! the defaults, and [`DeviceFollower`] decides which stream must be reopened
//! on which device. The platform layer performs the actual stream swap and
//! reports the outcome back via [`DeviceFollower::swap_succeeded`] /
//! [`DeviceFollower::swap_failed`].

use std::fmt;
use std::time::{Duration, Instant};

/// The two capture streams of a recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamKind {
    /// Capture endpoint (the user's microphone).
    Microphone,
    /// Render endpoint captured via loopback (what the PC plays).
    System,
}

impl fmt::Display for StreamKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StreamKind::Microphone => write!(f, "microphone"),
            StreamKind::System => write!(f, "system audio"),
        }
    }
}

/// What the OS currently reports for one stream kind.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceSnapshot {
    /// Name of the current default device, if any.
    pub default_name: Option<String>,
    /// Names of all devices that are currently present/active.
    pub present: Vec<String>,
}

impl DeviceSnapshot {
    fn is_present(&self, name: &str) -> bool {
        self.present.iter().any(|n| n == name)
    }
}

/// Source of device information. Implemented with WASAPI on Windows and by a
/// fake in the tests.
pub trait DeviceSource {
    fn snapshot(&self, kind: StreamKind) -> Result<DeviceSnapshot, String>;
}

/// Why a stream is being moved to another device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchReason {
    /// The default device changed while we were following the default.
    DefaultChanged,
    /// The device we were recording from is gone.
    ActiveDisappeared,
    /// The device the user explicitly picked is back.
    PreferredReturned,
    /// The stream is not running (it failed to open earlier or a swap failed).
    StreamMissing,
    /// The running stream reported an error (e.g. AUDCLNT_E_DEVICE_INVALIDATED).
    /// cpal ends a WASAPI stream after any error, so it delivers nothing more.
    StreamError,
    /// The running stream delivered no frames at all for
    /// [`NO_FRAMES_FAILOVER_AFTER`]. Frames that only contain silence (mute)
    /// never count as this.
    NoFrames,
    /// Another process plays on a different output device than the default
    /// (see `render_follow`): the loopback follows the playback.
    PlaybackFollowed,
}

/// How a running stream failed while its device is still listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamFailure {
    /// The stream reported an error.
    Error,
    /// The stream stopped delivering frames.
    NoFrames,
}

impl StreamFailure {
    fn reason(self) -> SwitchReason {
        match self {
            StreamFailure::Error => SwitchReason::StreamError,
            StreamFailure::NoFrames => SwitchReason::NoFrames,
        }
    }
}

impl fmt::Display for SwitchReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            SwitchReason::DefaultChanged => "default device changed",
            SwitchReason::ActiveDisappeared => "active device disappeared",
            SwitchReason::PreferredReturned => "selected device returned",
            SwitchReason::StreamMissing => "stream not running",
            SwitchReason::StreamError => "stream reported an error",
            SwitchReason::NoFrames => "stream delivered no audio frames",
            SwitchReason::PlaybackFollowed => "meeting app plays on another device",
        };
        f.write_str(text)
    }
}

/// A stream that must be (re)opened on another device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchAction {
    pub kind: StreamKind,
    /// Device the stream currently uses (`None` if no stream is running).
    pub from: Option<String>,
    pub to: String,
    pub reason: SwitchReason,
}

/// Result of evaluating the device state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Evaluation {
    /// Streams to reopen now.
    pub switches: Vec<SwitchAction>,
    /// The active device is gone but the OS has not picked a new default yet
    /// (or there is no device at all). The stream should be torn down and the
    /// caller should evaluate again shortly.
    pub lost: Vec<(StreamKind, Option<String>)>,
    /// True if the caller should schedule another evaluation (something is
    /// still unresolved: lost streams or failed swaps).
    pub retry: bool,
}

/// Inputs that capture what the PC plays (Stereo Mix, virtual cables) rather
/// than a microphone. Never picked as a fallback, or system audio would be
/// recorded twice.
fn is_loopback_like(name: &str) -> bool {
    let lower = name.to_lowercase();
    [
        "stereo mix",
        "stereomix",
        "what u hear",
        "cable output",
        "loopback",
    ]
    .iter()
    .any(|p| lower.contains(p))
}

/// Tracks one stream (microphone or system audio).
#[derive(Debug, Clone, PartialEq, Eq)]
struct StreamTracker {
    kind: StreamKind,
    /// `None`: follow the OS default. `Some(name)`: the user explicitly picked
    /// this device; use it whenever it is present, else fall back to default.
    preferred: Option<String>,
    /// Device the running stream is bound to (`None`: no stream running).
    active: Option<String>,
    /// Consecutive failed swap attempts (reset on success).
    failures: u32,
    /// A device whose stream failed (error or no frames) while it stayed
    /// listed; skipped as a target while another device is available. Never
    /// set because of what the audio contains.
    failed: Option<String>,
    /// The running stream is broken and must be reopened, even if no other
    /// device is available.
    broken: Option<StreamFailure>,
    /// System audio only: the output device another process actually plays
    /// to, while Windows' default is idle. Wins over the default, not over a
    /// device the user picked.
    playback: Option<String>,
}

impl StreamTracker {
    fn is_failed(&self, name: &str) -> bool {
        self.failed.as_deref() == Some(name)
    }

    fn target(&self, snap: &DeviceSnapshot) -> Option<String> {
        if let Some(pref) = &self.preferred {
            if snap.is_present(pref) && !self.is_failed(pref) {
                return Some(pref.clone());
            }
        }
        if let Some(playing) = &self.playback {
            if snap.is_present(playing) && !self.is_failed(playing) {
                return Some(playing.clone());
            }
        }
        match &snap.default_name {
            Some(default) if !self.is_failed(default) => Some(default.clone()),
            // The default failed: use any other device that is there. If
            // none is, stay on the default rather than on nothing.
            default => snap
                .present
                .iter()
                .find(|n| !self.is_failed(n) && !is_loopback_like(n))
                .cloned()
                .or_else(|| default.clone()),
        }
    }

    fn evaluate(&self, snap: &DeviceSnapshot, eval: &mut Evaluation) {
        let target = self.target(snap);
        let active_present = self
            .active
            .as_deref()
            .map(|a| snap.is_present(a))
            .unwrap_or(false);

        match (&self.active, target) {
            // Running on the right device: nothing to do.
            (Some(active), Some(target))
                if *active == target && active_present && self.broken.is_none() => {}
            // The stream broke and there is no other device: reopen it.
            (Some(active), Some(target)) if *active == target && active_present => {
                eval.switches.push(SwitchAction {
                    kind: self.kind,
                    from: Some(active.clone()),
                    to: target,
                    reason: self
                        .broken
                        .map_or(SwitchReason::StreamMissing, StreamFailure::reason),
                });
            }
            // Windows can still report the vanished device as default for a
            // moment after removal. Tear the dead stream down and look again.
            (Some(active), Some(target)) if *active == target => {
                eval.lost.push((self.kind, Some(active.clone())));
                eval.retry = true;
            }
            (Some(active), Some(target)) => {
                let reason = if !active_present {
                    SwitchReason::ActiveDisappeared
                } else if let Some(failure) = self.broken {
                    failure.reason()
                } else if self.preferred.as_deref() == Some(target.as_str()) {
                    SwitchReason::PreferredReturned
                } else if self.playback.as_deref() == Some(target.as_str()) {
                    SwitchReason::PlaybackFollowed
                } else {
                    SwitchReason::DefaultChanged
                };
                eval.switches.push(SwitchAction {
                    kind: self.kind,
                    from: Some(active.clone()),
                    to: target,
                    reason,
                });
            }
            (None, Some(target)) => {
                eval.switches.push(SwitchAction {
                    kind: self.kind,
                    from: None,
                    to: target,
                    reason: SwitchReason::StreamMissing,
                });
            }
            // No device to switch to. Keep a live stream; drop a dead one.
            (Some(active), None) => {
                if !active_present || self.broken.is_some() {
                    eval.lost.push((self.kind, Some(active.clone())));
                    eval.retry = true;
                }
            }
            (None, None) => {
                eval.retry = true;
            }
        }
    }
}

/// Decides which streams must move when devices or defaults change.
#[derive(Debug, Clone)]
pub struct DeviceFollower {
    trackers: Vec<StreamTracker>,
}

impl DeviceFollower {
    /// `mic_preferred` / `system_preferred`: `None` to follow the OS default,
    /// `Some(name)` for a device the user explicitly selected.
    /// `mic_active` / `system_active`: devices the streams were opened on, or
    /// `None` if that stream is not running. A kind is only tracked if it is
    /// part of the recording (`track_*`).
    pub fn new(
        track_mic: bool,
        mic_preferred: Option<String>,
        mic_active: Option<String>,
        track_system: bool,
        system_preferred: Option<String>,
        system_active: Option<String>,
    ) -> Self {
        let mut trackers = Vec::new();
        if track_mic {
            trackers.push(StreamTracker {
                kind: StreamKind::Microphone,
                preferred: mic_preferred,
                active: mic_active,
                failures: 0,
                failed: None,
                broken: None,
                playback: None,
            });
        }
        if track_system {
            trackers.push(StreamTracker {
                kind: StreamKind::System,
                preferred: system_preferred,
                active: system_active,
                failures: 0,
                failed: None,
                broken: None,
                playback: None,
            });
        }
        Self { trackers }
    }

    /// Kinds this follower manages.
    pub fn kinds(&self) -> Vec<StreamKind> {
        self.trackers.iter().map(|t| t.kind).collect()
    }

    /// Device the stream of `kind` is bound to, if a stream is running.
    pub fn active(&self, kind: StreamKind) -> Option<&str> {
        self.tracker(kind).and_then(|t| t.active.as_deref())
    }

    /// Evaluate the current device state. Snapshot errors for a kind are
    /// treated as "try again later".
    pub fn evaluate(&self, source: &dyn DeviceSource) -> Evaluation {
        let mut eval = Evaluation::default();
        for tracker in &self.trackers {
            match source.snapshot(tracker.kind) {
                Ok(snap) => tracker.evaluate(&snap, &mut eval),
                Err(_) => eval.retry = true,
            }
        }
        eval
    }

    /// The stream of `kind` was torn down (device lost, no replacement yet).
    pub fn stream_lost(&mut self, kind: StreamKind) {
        if let Some(t) = self.tracker_mut(kind) {
            t.active = None;
            t.broken = None;
        }
    }

    /// The running stream of `kind` on `device` failed (error, or no frames
    /// at all). Ignored unless `device` is the one the stream is bound to, so
    /// a late error from an old stream changes nothing. The device is not
    /// targeted again until [`clear_failed`](Self::clear_failed). Returns
    /// true if the failure was recorded.
    ///
    /// Silence is never a failure: a muted microphone keeps delivering frames.
    pub fn stream_failed(
        &mut self,
        kind: StreamKind,
        device: &str,
        failure: StreamFailure,
    ) -> bool {
        match self.tracker_mut(kind) {
            Some(t) if t.active.as_deref() == Some(device) => {
                t.broken = Some(failure);
                t.failed = Some(device.to_string());
                true
            }
            _ => false,
        }
    }

    /// Target the failed device again (Windows reported a change, or the
    /// retry wait ran out).
    pub fn clear_failed(&mut self, kind: StreamKind) {
        if let Some(t) = self.tracker_mut(kind) {
            t.failed = None;
        }
    }

    /// The device of `kind` currently excluded after a stream failure, if any.
    pub fn failed(&self, kind: StreamKind) -> Option<&str> {
        self.tracker(kind).and_then(|t| t.failed.as_deref())
    }

    /// Set the output device another process plays to (`None`: follow the
    /// default). Returns true if it changed.
    pub fn set_playback_device(&mut self, device: Option<&str>) -> bool {
        match self.tracker_mut(StreamKind::System) {
            Some(t) if t.playback.as_deref() != device => {
                t.playback = device.map(str::to_string);
                true
            }
            _ => false,
        }
    }

    /// The output device being followed because a meeting app plays there.
    pub fn playback_device(&self) -> Option<&str> {
        self.tracker(StreamKind::System)
            .and_then(|t| t.playback.as_deref())
    }

    /// A switch to `device` failed while the old stream was left running
    /// (open-new-before-stop-old). The device is skipped until
    /// [`clear_failed`](Self::clear_failed); the active stream stays.
    /// Returns the delay before the next try.
    pub fn target_open_failed(&mut self, kind: StreamKind, device: &str) -> Duration {
        match self.tracker_mut(kind) {
            Some(t) => {
                t.failed = Some(device.to_string());
                t.failures = t.failures.saturating_add(1);
                retry_delay(t.failures)
            }
            None => retry_delay(1),
        }
    }

    pub fn swap_succeeded(&mut self, kind: StreamKind, device: &str) {
        if let Some(t) = self.tracker_mut(kind) {
            t.active = Some(device.to_string());
            t.failures = 0;
            t.broken = None;
        }
    }

    /// A swap failed. The old stream is gone either way, so the kind is now
    /// without a stream; the next evaluation retries. Returns the delay to
    /// wait before retrying.
    pub fn swap_failed(&mut self, kind: StreamKind) -> Duration {
        match self.tracker_mut(kind) {
            Some(t) => {
                t.active = None;
                t.broken = None;
                t.failures = t.failures.saturating_add(1);
                retry_delay(t.failures)
            }
            None => retry_delay(1),
        }
    }

    /// Consecutive failed swap attempts for `kind` since the last success.
    pub fn failures(&self, kind: StreamKind) -> u32 {
        self.tracker(kind).map_or(0, |t| t.failures)
    }

    fn tracker(&self, kind: StreamKind) -> Option<&StreamTracker> {
        self.trackers.iter().find(|t| t.kind == kind)
    }

    fn tracker_mut(&mut self, kind: StreamKind) -> Option<&mut StreamTracker> {
        self.trackers.iter_mut().find(|t| t.kind == kind)
    }
}

/// How long the microphone may be gone before the user is told (looking for
/// one continues in the background). A headset that changes profile is back
/// well before this.
pub const MIC_LOST_AFTER: Duration = Duration::from_secs(5);

/// A change of the microphone worth telling and keeping with the meeting.
#[derive(Debug, Clone, PartialEq)]
pub enum MicChange {
    /// The recording has had no microphone since `start` (seconds into it).
    Lost { device: String, start: f64 },
    /// A microphone records again after a [`MicChange::Lost`].
    Back,
}

/// Notices that a recording goes on without its microphone, whatever the
/// cause: a replacement that cannot be opened, or no other microphone at
/// all. A recording that started without one never had it to lose.
#[derive(Debug, Default)]
pub struct MicOutage {
    device: Option<String>,
    since: Option<(Instant, f64)>,
    told: bool,
}

impl MicOutage {
    /// `active`: the microphone that records now. `at`: seconds into the
    /// recording. Call often; each change is returned once.
    pub fn check(&mut self, active: Option<&str>, now: Instant, at: f64) -> Option<MicChange> {
        if let Some(active) = active {
            if self.device.as_deref() != Some(active) {
                self.device = Some(active.to_string());
            }
            self.since = None;
            return std::mem::take(&mut self.told).then_some(MicChange::Back);
        }
        let device = self.device.clone()?;
        let (since, start) = *self.since.get_or_insert((now, at));
        if self.told || now.saturating_duration_since(since) < MIC_LOST_AFTER {
            return None;
        }
        self.told = true;
        Some(MicChange::Lost { device, start })
    }
}

/// What to tell the user after a failed swap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureNotice {
    /// Nothing new to say; retrying quietly.
    None,
    /// First failure in a row: the switch did not work.
    SwapFailed,
}

/// Notify once when switching starts failing, not on every retry. That it
/// keeps failing is told by [`MicOutage`].
pub fn failure_notice(failures: u32) -> FailureNotice {
    match failures {
        1 => FailureNotice::SwapFailed,
        _ => FailureNotice::None,
    }
}

/// Backoff between failed swap attempts: 0.5 s, 1 s, 2 s, 4 s, then 5 s.
pub fn retry_delay(failures: u32) -> Duration {
    let ms = 500u64.saturating_mul(1u64 << failures.saturating_sub(1).min(4));
    Duration::from_millis(ms.min(5_000))
}

/// Peak amplitude at or below which a buffer counts as silent (muted
/// headsets deliver exact zeros). Only used for logging: silence is never a
/// reason to switch devices.
pub const SILENCE_PEAK: f32 = 1.0e-5;
/// Silent frames for this long are logged once ("silent frames ignored").
pub const SILENT_LOG_AFTER: Duration = Duration::from_secs(1);
/// A running microphone stream that delivers no frames at all for this long
/// has failed, and another device is used.
pub const NO_FRAMES_FAILOVER_AFTER: Duration = Duration::from_secs(2);
/// How long a failed device stays excluded if Windows reports no change for it.
pub const FAILED_RETRY_AFTER: Duration = Duration::from_secs(120);

/// State of a running microphone stream, judged from when it last delivered
/// frames and when it last delivered sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicHealth {
    /// Frames with sound are arriving.
    Ok,
    /// Frames are arriving but contain only silence (mute, or nobody
    /// talking). Logged and otherwise ignored.
    SilentFrames,
    /// No frames at all for [`NO_FRAMES_FAILOVER_AFTER`]: the stream failed.
    NoFrames,
}

/// `since_frame`: time since the stream last delivered any frame (or since it
/// was opened, if it never did). `since_sound`: time since the last frame
/// above [`SILENCE_PEAK`] (`None`: no frame yet). Only `since_frame` can lead
/// to a failover; what the frames contain never does.
pub fn assess_microphone(since_frame: Duration, since_sound: Option<Duration>) -> MicHealth {
    if since_frame >= NO_FRAMES_FAILOVER_AFTER {
        MicHealth::NoFrames
    } else if since_frame < SILENT_LOG_AFTER && since_sound.is_some_and(|s| s >= SILENT_LOG_AFTER) {
        // Silent frames are still arriving; a stream that has stopped
        // delivering is not "muted".
        MicHealth::SilentFrames
    } else {
        MicHealth::Ok
    }
}

/// Where the microphone watchdog reads the running stream's frames from
/// (the recording state, fed by the capture callback).
pub trait MicSignal {
    /// Time since the stream last delivered any frame (`None`: none yet).
    fn since_frame(&self) -> Option<Duration>;
    /// Time since the stream last delivered sound (`None`: no frame yet).
    fn since_sound(&self) -> Option<Duration>;
    /// A new stream was opened: forget the old stream's frames.
    fn reset(&self);
}

/// What [`MicWatchdog::check`] found, for the platform layer to log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MicCheck {
    /// Nothing new.
    Quiet,
    /// The stream on `device` delivered no frames for `since_frame` and was
    /// marked failed: evaluate now.
    Failover {
        device: String,
        since_frame: Duration,
    },
    /// A silent stretch started on `device` (muted or quiet). Ignored.
    SilenceStarted {
        device: String,
        silent_for: Duration,
    },
    /// `device` delivers sound again after a silent stretch.
    SoundResumed { device: String },
}

/// Watches the active microphone stream for missing frames. Silent frames
/// (mute) are reported once per silent stretch and never fail the stream.
#[derive(Debug)]
pub struct MicWatchdog {
    /// When the current stream started counting frames.
    opened_at: Instant,
    /// A silent stretch was reported and has not ended yet.
    silence_logged: bool,
}

impl MicWatchdog {
    pub fn new(now: Instant) -> Self {
        Self {
            opened_at: now,
            silence_logged: false,
        }
    }

    /// Start the no-frames clock from `now` (the recording went live).
    pub fn start_clock(&mut self, now: Instant) {
        self.opened_at = now;
    }

    /// A swap of `kind` to `device` succeeded. For the microphone, the new
    /// stream is judged on its own frames from `now`, not the old one's.
    pub fn swap_succeeded(
        &mut self,
        follower: &mut DeviceFollower,
        kind: StreamKind,
        device: &str,
        signal: &dyn MicSignal,
        now: Instant,
    ) {
        follower.swap_succeeded(kind, device);
        if kind == StreamKind::Microphone {
            signal.reset();
            self.opened_at = now;
            self.silence_logged = false;
        }
    }

    /// Judge the active microphone stream. Only missing frames mark it as
    /// failed; what the frames contain never does.
    pub fn check(
        &mut self,
        follower: &mut DeviceFollower,
        signal: &dyn MicSignal,
        now: Instant,
    ) -> MicCheck {
        let Some(active) = follower.active(StreamKind::Microphone).map(str::to_string) else {
            return MicCheck::Quiet;
        };
        let since_frame = signal
            .since_frame()
            .unwrap_or_else(|| now.saturating_duration_since(self.opened_at));
        let since_sound = signal.since_sound();
        match assess_microphone(since_frame, since_sound) {
            MicHealth::NoFrames => {
                if follower.stream_failed(StreamKind::Microphone, &active, StreamFailure::NoFrames)
                {
                    MicCheck::Failover {
                        device: active,
                        since_frame,
                    }
                } else {
                    MicCheck::Quiet
                }
            }
            MicHealth::SilentFrames if !self.silence_logged => {
                self.silence_logged = true;
                MicCheck::SilenceStarted {
                    device: active,
                    silent_for: since_sound.unwrap_or_default(),
                }
            }
            MicHealth::Ok if self.silence_logged => {
                self.silence_logged = false;
                MicCheck::SoundResumed { device: active }
            }
            _ => MicCheck::Quiet,
        }
    }
}

/// Windows-1252 characters for the bytes 0x80..=0x9F (0 = undefined).
const CP1252_HIGH: [u16; 32] = [
    0x20AC, 0, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039,
    0x0152, 0, 0x017D, 0, 0, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC,
    0x2122, 0x0161, 0x203A, 0x0153, 0, 0x017E, 0x0178,
];

/// Undo UTF-8 text that was decoded as Windows-1252/Latin-1 and encoded as
/// UTF-8 again ("pÃ¥" -> "på"). Text that is not such a double encoding is
/// returned unchanged.
pub fn repair_double_utf8(text: &str) -> String {
    if text.is_ascii() {
        return text.to_string();
    }
    let mut bytes = Vec::with_capacity(text.len());
    for c in text.chars() {
        let code = c as u32;
        let byte = if code < 0x80 || (0xA0..=0xFF).contains(&code) {
            code as u8
        } else if let Some(i) = CP1252_HIGH.iter().position(|&h| h as u32 == code && h != 0) {
            0x80 + i as u8
        } else if (0x80..=0x9F).contains(&code) {
            code as u8
        } else {
            return text.to_string();
        };
        bytes.push(byte);
    }
    match String::from_utf8(bytes) {
        // Only a real repair if it actually shortened the text.
        Ok(fixed) if fixed.chars().count() < text.chars().count() => fixed,
        _ => text.to_string(),
    }
}

/// Number of silence samples to emit so that a stream that has been missing
/// for `elapsed` is filled up to real time, given `emitted` samples so far.
/// Driven by elapsed wall-clock time, so timer jitter does not accumulate.
pub fn silence_samples_due(elapsed: Duration, emitted: u64, sample_rate: u32) -> u64 {
    let expected = (elapsed.as_secs_f64() * sample_rate as f64) as u64;
    expected.saturating_sub(emitted)
}

/// One line describing a completed or failed switch, for the log.
pub fn describe_switch(action: &SwitchAction, took: Duration, outcome: Result<(), &str>) -> String {
    let from = action.from.as_deref().unwrap_or("<none>");
    match outcome {
        Ok(()) => format!(
            "{} switched '{}' -> '{}' ({}), gap filled with silence, took {} ms",
            action.kind,
            from,
            action.to,
            action.reason,
            took.as_millis()
        ),
        Err(e) => format!(
            "{} switch '{}' -> '{}' ({}) FAILED after {} ms: {}",
            action.kind,
            from,
            action.to,
            action.reason,
            took.as_millis(),
            e
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    const LAPTOP_MIC: &str = "Microphone Array (Realtek(R) Audio)";
    const SPEAKERS: &str = "Speakers (Realtek(R) Audio)";
    const HEADSET_MIC: &str = "Headset Microphone (Jabra Evolve2 65)";
    const HEADSET_OUT: &str = "Headset Earphone (Jabra Evolve2 65)";
    const USB_MIC: &str = "Yeti Stereo Microphone";

    /// Fake device source: a mutable view of what "Windows" reports.
    #[derive(Default)]
    struct FakeDevices {
        state: RefCell<HashMap<StreamKind, DeviceSnapshot>>,
        failing: RefCell<Vec<StreamKind>>,
    }

    impl FakeDevices {
        fn new(mics: &[&str], mic_default: &str, outs: &[&str], out_default: &str) -> Self {
            let fake = FakeDevices::default();
            fake.set(StreamKind::Microphone, mics, Some(mic_default));
            fake.set(StreamKind::System, outs, Some(out_default));
            fake
        }

        fn set(&self, kind: StreamKind, present: &[&str], default: Option<&str>) {
            self.state.borrow_mut().insert(
                kind,
                DeviceSnapshot {
                    default_name: default.map(str::to_string),
                    present: present.iter().map(|s| s.to_string()).collect(),
                },
            );
        }

        fn unplug_headset(&self) {
            self.set(StreamKind::Microphone, &[LAPTOP_MIC], Some(LAPTOP_MIC));
            self.set(StreamKind::System, &[SPEAKERS], Some(SPEAKERS));
        }

        fn plug_headset(&self) {
            self.set(
                StreamKind::Microphone,
                &[LAPTOP_MIC, HEADSET_MIC],
                Some(HEADSET_MIC),
            );
            self.set(
                StreamKind::System,
                &[SPEAKERS, HEADSET_OUT],
                Some(HEADSET_OUT),
            );
        }
    }

    impl DeviceSource for FakeDevices {
        fn snapshot(&self, kind: StreamKind) -> Result<DeviceSnapshot, String> {
            if self.failing.borrow().contains(&kind) {
                return Err("enumeration failed".into());
            }
            Ok(self.state.borrow().get(&kind).cloned().unwrap_or_default())
        }
    }

    /// Applies an evaluation the way the platform layer does, assuming every
    /// swap succeeds. Returns the switches that were performed.
    fn apply(follower: &mut DeviceFollower, eval: &Evaluation) -> Vec<SwitchAction> {
        for (kind, _) in &eval.lost {
            follower.stream_lost(*kind);
        }
        for s in &eval.switches {
            follower.swap_succeeded(s.kind, &s.to);
        }
        eval.switches.clone()
    }

    fn following_headset() -> (FakeDevices, DeviceFollower) {
        let fake = FakeDevices::new(
            &[LAPTOP_MIC, HEADSET_MIC],
            HEADSET_MIC,
            &[SPEAKERS, HEADSET_OUT],
            HEADSET_OUT,
        );
        let follower = DeviceFollower::new(
            true,
            None,
            Some(HEADSET_MIC.into()),
            true,
            None,
            Some(HEADSET_OUT.into()),
        );
        (fake, follower)
    }

    #[test]
    fn steady_state_does_nothing() {
        let (fake, follower) = following_headset();
        assert_eq!(follower.evaluate(&fake), Evaluation::default());
    }

    #[test]
    fn headset_unplugged_moves_both_streams_to_new_defaults() {
        let (fake, mut follower) = following_headset();
        fake.unplug_headset();

        let eval = follower.evaluate(&fake);
        assert!(!eval.retry);
        let switches = apply(&mut follower, &eval);
        assert_eq!(
            switches,
            vec![
                SwitchAction {
                    kind: StreamKind::Microphone,
                    from: Some(HEADSET_MIC.into()),
                    to: LAPTOP_MIC.into(),
                    reason: SwitchReason::ActiveDisappeared,
                },
                SwitchAction {
                    kind: StreamKind::System,
                    from: Some(HEADSET_OUT.into()),
                    to: SPEAKERS.into(),
                    reason: SwitchReason::ActiveDisappeared,
                },
            ]
        );
        assert_eq!(follower.active(StreamKind::Microphone), Some(LAPTOP_MIC));
        assert_eq!(follower.active(StreamKind::System), Some(SPEAKERS));
        // Settled: nothing more to do.
        assert_eq!(follower.evaluate(&fake), Evaluation::default());
    }

    #[test]
    fn headset_back_as_default_switches_back_no_sticky_fallback() {
        let (fake, mut follower) = following_headset();
        fake.unplug_headset();
        let eval = follower.evaluate(&fake);
        apply(&mut follower, &eval);

        fake.plug_headset();
        let eval = follower.evaluate(&fake);
        let switches = apply(&mut follower, &eval);
        assert_eq!(switches.len(), 2);
        assert!(switches
            .iter()
            .all(|s| s.reason == SwitchReason::DefaultChanged));
        assert_eq!(follower.active(StreamKind::Microphone), Some(HEADSET_MIC));
        assert_eq!(follower.active(StreamKind::System), Some(HEADSET_OUT));
    }

    #[test]
    fn two_unplug_replug_cycles() {
        let (fake, mut follower) = following_headset();
        let mut total = 0;
        for _ in 0..2 {
            fake.unplug_headset();
            let eval = follower.evaluate(&fake);
            total += apply(&mut follower, &eval).len();
            fake.plug_headset();
            let eval = follower.evaluate(&fake);
            total += apply(&mut follower, &eval).len();
        }
        assert_eq!(total, 8);
        assert_eq!(follower.evaluate(&fake), Evaluation::default());
    }

    #[test]
    fn headset_present_but_no_longer_default_follows_default() {
        // User switches default output to the speakers in Windows settings
        // while the headset stays connected.
        let (fake, mut follower) = following_headset();
        fake.set(StreamKind::System, &[SPEAKERS, HEADSET_OUT], Some(SPEAKERS));
        let eval = follower.evaluate(&fake);
        let switches = apply(&mut follower, &eval);
        assert_eq!(
            switches,
            vec![SwitchAction {
                kind: StreamKind::System,
                from: Some(HEADSET_OUT.into()),
                to: SPEAKERS.into(),
                reason: SwitchReason::DefaultChanged,
            }]
        );
    }

    #[test]
    fn stale_default_waits_and_tears_down_dead_stream() {
        // Device removed, but Windows still reports it as default.
        let (fake, mut follower) = following_headset();
        fake.set(StreamKind::Microphone, &[LAPTOP_MIC], Some(HEADSET_MIC));
        let eval = follower.evaluate(&fake);
        assert!(eval.switches.is_empty());
        assert_eq!(
            eval.lost,
            vec![(StreamKind::Microphone, Some(HEADSET_MIC.into()))]
        );
        assert!(eval.retry);
        apply(&mut follower, &eval);
        assert_eq!(follower.active(StreamKind::Microphone), None);

        // Windows catches up.
        fake.set(StreamKind::Microphone, &[LAPTOP_MIC], Some(LAPTOP_MIC));
        let eval = follower.evaluate(&fake);
        assert_eq!(
            eval.switches,
            vec![SwitchAction {
                kind: StreamKind::Microphone,
                from: None,
                to: LAPTOP_MIC.into(),
                reason: SwitchReason::StreamMissing,
            }]
        );
    }

    #[test]
    fn no_devices_left_keeps_retrying() {
        let (fake, mut follower) = following_headset();
        fake.set(StreamKind::Microphone, &[], None);
        let eval = follower.evaluate(&fake);
        assert_eq!(
            eval.lost,
            vec![(StreamKind::Microphone, Some(HEADSET_MIC.into()))]
        );
        assert!(eval.retry);
        apply(&mut follower, &eval);
        let eval = follower.evaluate(&fake);
        assert!(eval.switches.is_empty() && eval.lost.is_empty() && eval.retry);
    }

    #[test]
    fn pinned_device_is_kept_when_default_changes() {
        let fake = FakeDevices::new(&[LAPTOP_MIC, USB_MIC], LAPTOP_MIC, &[SPEAKERS], SPEAKERS);
        let mut follower = DeviceFollower::new(
            true,
            Some(USB_MIC.into()),
            Some(USB_MIC.into()),
            true,
            None,
            Some(SPEAKERS.into()),
        );
        fake.set(
            StreamKind::Microphone,
            &[LAPTOP_MIC, USB_MIC, HEADSET_MIC],
            Some(HEADSET_MIC),
        );
        assert_eq!(follower.evaluate(&fake), Evaluation::default());

        // The pinned mic disappears: fall back to the default.
        fake.set(
            StreamKind::Microphone,
            &[LAPTOP_MIC, HEADSET_MIC],
            Some(HEADSET_MIC),
        );
        let eval = follower.evaluate(&fake);
        apply(&mut follower, &eval);
        assert_eq!(follower.active(StreamKind::Microphone), Some(HEADSET_MIC));

        // And it comes back: return to it even though it is not the default.
        fake.set(
            StreamKind::Microphone,
            &[LAPTOP_MIC, USB_MIC, HEADSET_MIC],
            Some(HEADSET_MIC),
        );
        let eval = follower.evaluate(&fake);
        assert_eq!(
            eval.switches,
            vec![SwitchAction {
                kind: StreamKind::Microphone,
                from: Some(HEADSET_MIC.into()),
                to: USB_MIC.into(),
                reason: SwitchReason::PreferredReturned,
            }]
        );
    }

    #[test]
    fn system_stream_that_failed_at_start_is_opened_later() {
        let fake = FakeDevices::new(&[LAPTOP_MIC], LAPTOP_MIC, &[SPEAKERS], SPEAKERS);
        let follower = DeviceFollower::new(true, None, Some(LAPTOP_MIC.into()), true, None, None);
        let eval = follower.evaluate(&fake);
        assert_eq!(
            eval.switches,
            vec![SwitchAction {
                kind: StreamKind::System,
                from: None,
                to: SPEAKERS.into(),
                reason: SwitchReason::StreamMissing,
            }]
        );
    }

    #[test]
    fn untracked_kind_is_ignored() {
        let fake = FakeDevices::new(&[LAPTOP_MIC], LAPTOP_MIC, &[SPEAKERS], SPEAKERS);
        let follower = DeviceFollower::new(true, None, Some(LAPTOP_MIC.into()), false, None, None);
        assert_eq!(follower.kinds(), vec![StreamKind::Microphone]);
        assert_eq!(follower.evaluate(&fake), Evaluation::default());
    }

    #[test]
    fn failed_swap_backs_off_and_retries() {
        let (fake, mut follower) = following_headset();
        fake.unplug_headset();
        let eval = follower.evaluate(&fake);
        let mic = eval.switches[0].clone();

        assert_eq!(follower.swap_failed(mic.kind), Duration::from_millis(500));
        assert_eq!(follower.active(StreamKind::Microphone), None);
        // Next evaluation tries again (stream missing now).
        let eval = follower.evaluate(&fake);
        assert!(eval
            .switches
            .iter()
            .any(|s| s.kind == StreamKind::Microphone && s.reason == SwitchReason::StreamMissing));
        assert_eq!(follower.swap_failed(mic.kind), Duration::from_millis(1000));
        assert_eq!(follower.swap_failed(mic.kind), Duration::from_millis(2000));
        assert_eq!(follower.swap_failed(mic.kind), Duration::from_millis(4000));
        assert_eq!(follower.swap_failed(mic.kind), Duration::from_millis(5000));
        assert_eq!(follower.swap_failed(mic.kind), Duration::from_millis(5000));
        follower.swap_succeeded(mic.kind, &mic.to);
        assert_eq!(follower.swap_failed(mic.kind), Duration::from_millis(500));
    }

    #[test]
    fn enumeration_error_requests_retry_without_switching() {
        let (fake, follower) = following_headset();
        fake.unplug_headset();
        fake.failing.borrow_mut().push(StreamKind::System);
        let eval = follower.evaluate(&fake);
        assert!(eval.retry);
        assert_eq!(eval.switches.len(), 1);
        assert_eq!(eval.switches[0].kind, StreamKind::Microphone);
    }

    #[test]
    fn silence_fill_tracks_wall_clock() {
        let rate = 48_000;
        assert_eq!(silence_samples_due(Duration::from_millis(0), 0, rate), 0);
        assert_eq!(
            silence_samples_due(Duration::from_millis(100), 0, rate),
            4_800
        );
        // Late tick catches up exactly; nothing is double-counted.
        assert_eq!(
            silence_samples_due(Duration::from_millis(350), 4_800, rate),
            12_000
        );
        assert_eq!(
            silence_samples_due(Duration::from_millis(350), 16_800, rate),
            0
        );
        // A 1.5 s gap is filled with 1.5 s of samples in total.
        let mut emitted = 0;
        for ms in (0..=1500).step_by(37) {
            emitted += silence_samples_due(Duration::from_millis(ms), emitted, rate);
        }
        emitted += silence_samples_due(Duration::from_millis(1500), emitted, rate);
        assert_eq!(emitted, 72_000);
    }

    #[test]
    fn switch_description_names_devices_reason_and_duration() {
        let action = SwitchAction {
            kind: StreamKind::System,
            from: Some(HEADSET_OUT.into()),
            to: SPEAKERS.into(),
            reason: SwitchReason::ActiveDisappeared,
        };
        let ok = describe_switch(&action, Duration::from_millis(412), Ok(()));
        assert_eq!(
            ok,
            "system audio switched 'Headset Earphone (Jabra Evolve2 65)' -> 'Speakers (Realtek(R) Audio)' (active device disappeared), gap filled with silence, took 412 ms"
        );
        let err = describe_switch(&action, Duration::from_millis(80), Err("boom"));
        assert!(err.contains("FAILED after 80 ms: boom"));
    }

    #[test]
    fn a_microphone_that_stays_away_is_told_once() {
        let start = Instant::now();
        let after = |seconds: f64| start + Duration::from_secs_f64(seconds);
        let mut outage = MicOutage::default();
        // Started without a microphone: told at the start, not here.
        assert_eq!(outage.check(None, after(0.0), 0.0), None);
        assert_eq!(outage.check(None, after(60.0), 60.0), None);
        assert_eq!(outage.check(Some(HEADSET_MIC), after(61.0), 61.0), None);

        // A short gap is a switch of device.
        assert_eq!(outage.check(None, after(70.0), 70.0), None);
        assert_eq!(outage.check(None, after(74.0), 74.0), None);
        assert_eq!(outage.check(Some(LAPTOP_MIC), after(74.5), 74.5), None);

        // Gone, and nothing takes its place. The recording was paused
        // before: its own time is what counts for the meeting.
        assert_eq!(outage.check(None, after(100.0), 80.0), None);
        assert_eq!(
            outage.check(None, after(105.0), 85.0),
            Some(MicChange::Lost {
                device: LAPTOP_MIC.into(),
                start: 80.0
            })
        );
        assert_eq!(outage.check(None, after(200.0), 180.0), None);
        assert_eq!(
            outage.check(Some(HEADSET_MIC), after(201.0), 181.0),
            Some(MicChange::Back)
        );
        assert_eq!(outage.check(Some(HEADSET_MIC), after(202.0), 182.0), None);
    }

    /// The only microphone is unplugged: no switch is tried, so no failed
    /// switch tells the user.
    #[test]
    fn losing_the_only_microphone_is_an_outage() {
        let mut follower =
            DeviceFollower::new(true, None, Some(HEADSET_MIC.into()), false, None, None);
        struct NoDevices;
        impl DeviceSource for NoDevices {
            fn snapshot(&self, _: StreamKind) -> Result<DeviceSnapshot, String> {
                Ok(DeviceSnapshot::default())
            }
        }
        let mut outage = MicOutage::default();
        let start = Instant::now();
        let active = |f: &DeviceFollower| f.active(StreamKind::Microphone).map(str::to_string);
        assert_eq!(outage.check(active(&follower).as_deref(), start, 9.0), None);
        let eval = follower.evaluate(&NoDevices);
        assert!(eval.switches.is_empty());
        assert_eq!(eval.lost.len(), 1);
        follower.stream_lost(StreamKind::Microphone);
        assert_eq!(
            outage.check(active(&follower).as_deref(), start, 10.0),
            None
        );
        assert!(follower.evaluate(&NoDevices).switches.is_empty());
        assert_eq!(follower.failures(StreamKind::Microphone), 0);
        assert!(matches!(
            outage.check(active(&follower).as_deref(), start + MIC_LOST_AFTER, 15.0),
            Some(MicChange::Lost { start, .. }) if start == 10.0
        ));
    }

    #[test]
    fn failed_swaps_notify_once() {
        let mut follower = DeviceFollower::new(
            true,
            None,
            Some(HEADSET_MIC.into()),
            true,
            None,
            Some(HEADSET_OUT.into()),
        );
        let notices: Vec<FailureNotice> = (0..6)
            .map(|_| {
                follower.swap_failed(StreamKind::Microphone);
                failure_notice(follower.failures(StreamKind::Microphone))
            })
            .collect();
        assert_eq!(
            notices,
            vec![
                FailureNotice::SwapFailed,
                FailureNotice::None,
                FailureNotice::None,
                FailureNotice::None,
                FailureNotice::None,
                FailureNotice::None,
            ]
        );
        // The other stream is unaffected, and a success starts over.
        assert_eq!(follower.failures(StreamKind::System), 0);
        follower.swap_succeeded(StreamKind::Microphone, LAPTOP_MIC);
        assert_eq!(follower.failures(StreamKind::Microphone), 0);
        follower.swap_failed(StreamKind::Microphone);
        assert_eq!(
            failure_notice(follower.failures(StreamKind::Microphone)),
            FailureNotice::SwapFailed
        );
    }

    // --- Mute is never a failure; only a failed stream is ----------------------

    /// A capture stream on a fake clock, recording frames the way
    /// `RecordingState::note_input_buffer` does.
    struct FakeSignal {
        now: Cell<Instant>,
        last_frame: Cell<Option<Instant>>,
        last_sound: Cell<Option<Instant>>,
    }

    impl FakeSignal {
        fn new(now: Instant) -> Self {
            Self {
                now: Cell::new(now),
                last_frame: Cell::new(None),
                last_sound: Cell::new(None),
            }
        }

        fn buffer(&self, peak: f32) {
            let now = self.now.get();
            self.last_frame.set(Some(now));
            if peak > SILENCE_PEAK || self.last_sound.get().is_none() {
                self.last_sound.set(Some(now));
            }
        }
    }

    impl MicSignal for FakeSignal {
        fn since_frame(&self) -> Option<Duration> {
            self.last_frame.get().map(|t| self.now.get() - t)
        }
        fn since_sound(&self) -> Option<Duration> {
            self.last_sound.get().map(|t| self.now.get() - t)
        }
        fn reset(&self) {
            self.last_frame.set(None);
            self.last_sound.set(None);
        }
    }

    /// Drives the microphone watchdog the way the Windows follower does:
    /// every `step` the stream may deliver a buffer (`Some(peak)`) or nothing
    /// (`None`), then the watchdog checks and the follower evaluates; switches
    /// go through [`MicWatchdog::swap_succeeded`]. Returns the switches
    /// performed and the watchdog reports during `duration`.
    fn run_mic(
        fake: &FakeDevices,
        follower: &mut DeviceFollower,
        duration: Duration,
        step: Duration,
        buffer: impl Fn(Duration) -> Option<f32>,
    ) -> (Vec<SwitchAction>, Vec<MicCheck>) {
        let t0 = Instant::now();
        let signal = FakeSignal::new(t0);
        let mut watchdog = MicWatchdog::new(t0); // stream opened at t = 0
        let mut performed = Vec::new();
        let mut checks = Vec::new();
        let mut elapsed = Duration::ZERO;
        while elapsed <= duration {
            let now = t0 + elapsed;
            signal.now.set(now);
            if let Some(peak) = buffer(elapsed) {
                signal.buffer(peak);
            }
            let check = watchdog.check(follower, &signal, now);
            if check != MicCheck::Quiet {
                checks.push(check);
            }
            let eval = follower.evaluate(fake);
            for (kind, _) in &eval.lost {
                follower.stream_lost(*kind);
            }
            for s in &eval.switches {
                watchdog.swap_succeeded(follower, s.kind, &s.to, &signal, now);
            }
            performed.extend(eval.switches.iter().cloned());
            elapsed += step;
        }
        (performed, checks)
    }

    #[test]
    fn thirty_seconds_of_muted_zero_frames_never_switch() {
        let (fake, mut follower) = following_headset();
        // Headset muted: WASAPI keeps delivering 10 ms buffers of exact zeros.
        let (switches, checks) = run_mic(
            &fake,
            &mut follower,
            Duration::from_secs(30),
            Duration::from_millis(10),
            |_| Some(0.0),
        );
        assert_eq!(switches, vec![]);
        assert_eq!(follower.active(StreamKind::Microphone), Some(HEADSET_MIC));
        assert_eq!(follower.failed(StreamKind::Microphone), None);
        // Reported once as ignored silence, after one second.
        assert_eq!(
            checks,
            vec![MicCheck::SilenceStarted {
                device: HEADSET_MIC.into(),
                silent_for: SILENT_LOG_AFTER,
            }]
        );
    }

    #[test]
    fn muted_microphone_is_reported_as_silent_frames_not_failure() {
        let thirty = Some(Duration::from_secs(30));
        assert_eq!(
            assess_microphone(Duration::from_millis(10), thirty),
            MicHealth::SilentFrames
        );
        assert_eq!(
            assess_microphone(Duration::from_millis(10), Some(Duration::from_millis(900))),
            MicHealth::Ok
        );
        // An hour of mute is still not a failure.
        assert_eq!(
            assess_microphone(Duration::from_millis(10), Some(Duration::from_secs(3600))),
            MicHealth::SilentFrames
        );
    }

    #[test]
    fn low_volume_mute_and_unmute_cycles_never_switch() {
        let (fake, mut follower) = following_headset();
        // Quiet speech, then mute, then speech again, for a minute.
        let (switches, checks) = run_mic(
            &fake,
            &mut follower,
            Duration::from_secs(60),
            Duration::from_millis(10),
            |t| {
                Some(if (t.as_secs() / 7) % 2 == 0 {
                    0.0
                } else {
                    3.0e-5
                })
            },
        );
        assert_eq!(switches, vec![]);
        assert!(checks
            .iter()
            .all(|c| !matches!(c, MicCheck::Failover { .. })));
        // Each mute is reported once, each unmute once.
        assert!(checks.contains(&MicCheck::SoundResumed {
            device: HEADSET_MIC.into()
        }));
    }

    #[test]
    fn two_seconds_without_frames_fails_over() {
        let (fake, mut follower) = following_headset();
        // Frames for 5 s, then the stream stops delivering anything.
        let (switches, checks) = run_mic(
            &fake,
            &mut follower,
            Duration::from_millis(7_500),
            Duration::from_millis(10),
            |t| (t < Duration::from_secs(5)).then_some(0.2),
        );
        // The new laptop stream gets its own two seconds: one failover only.
        assert_eq!(
            checks,
            vec![MicCheck::Failover {
                device: HEADSET_MIC.into(),
                since_frame: NO_FRAMES_FAILOVER_AFTER,
            }]
        );
        assert_eq!(
            switches,
            vec![SwitchAction {
                kind: StreamKind::Microphone,
                from: Some(HEADSET_MIC.into()),
                to: LAPTOP_MIC.into(),
                reason: SwitchReason::NoFrames,
            }]
        );
        assert_eq!(follower.active(StreamKind::Microphone), Some(LAPTOP_MIC));
        // No ping-pong back to the failed headset while it stays excluded.
        assert_eq!(follower.evaluate(&fake), Evaluation::default());
    }

    #[test]
    fn stream_that_never_delivers_frames_fails_over_after_two_seconds() {
        let (fake, mut follower) = following_headset();
        let (switches, checks) = run_mic(
            &fake,
            &mut follower,
            Duration::from_millis(2_500),
            Duration::from_millis(10),
            |_| None,
        );
        assert_eq!(switches.len(), 1);
        assert_eq!(switches[0].reason, SwitchReason::NoFrames);
        assert_eq!(
            checks,
            vec![MicCheck::Failover {
                device: HEADSET_MIC.into(),
                since_frame: NO_FRAMES_FAILOVER_AFTER,
            }]
        );
    }

    #[test]
    fn no_frames_threshold_is_two_seconds() {
        assert_eq!(
            assess_microphone(Duration::from_millis(1_990), None),
            MicHealth::Ok
        );
        assert_eq!(
            assess_microphone(Duration::from_secs(2), None),
            MicHealth::NoFrames
        );
        // Not even recent sound keeps a stream alive that delivers nothing.
        assert_eq!(
            assess_microphone(Duration::from_secs(2), Some(Duration::from_secs(2))),
            MicHealth::NoFrames
        );
    }

    #[test]
    fn device_invalidated_fails_over() {
        // The headset stays listed and default, but its stream reports
        // AUDCLNT_E_DEVICE_INVALIDATED (cpal: DeviceNotAvailable).
        let (fake, mut follower) = following_headset();
        assert!(follower.stream_failed(StreamKind::Microphone, HEADSET_MIC, StreamFailure::Error));
        let eval = follower.evaluate(&fake);
        assert_eq!(
            eval.switches,
            vec![SwitchAction {
                kind: StreamKind::Microphone,
                from: Some(HEADSET_MIC.into()),
                to: LAPTOP_MIC.into(),
                reason: SwitchReason::StreamError,
            }]
        );
        apply(&mut follower, &eval);
        assert_eq!(follower.evaluate(&fake), Evaluation::default());
    }

    #[test]
    fn system_stream_error_fails_over_to_another_output() {
        let (fake, mut follower) = following_headset();
        assert!(follower.stream_failed(StreamKind::System, HEADSET_OUT, StreamFailure::Error));
        let eval = follower.evaluate(&fake);
        assert_eq!(eval.switches.len(), 1);
        assert_eq!(eval.switches[0].to, SPEAKERS);
        assert_eq!(eval.switches[0].reason, SwitchReason::StreamError);
    }

    #[test]
    fn failed_stream_without_alternative_is_reopened() {
        let fake = FakeDevices::new(&[HEADSET_MIC], HEADSET_MIC, &[SPEAKERS], SPEAKERS);
        let mut follower = DeviceFollower::new(
            true,
            None,
            Some(HEADSET_MIC.into()),
            true,
            None,
            Some(SPEAKERS.into()),
        );
        follower.stream_failed(StreamKind::Microphone, HEADSET_MIC, StreamFailure::Error);
        let eval = follower.evaluate(&fake);
        assert_eq!(
            eval.switches,
            vec![SwitchAction {
                kind: StreamKind::Microphone,
                from: Some(HEADSET_MIC.into()),
                to: HEADSET_MIC.into(),
                reason: SwitchReason::StreamError,
            }]
        );
        apply(&mut follower, &eval);
        assert_eq!(follower.evaluate(&fake), Evaluation::default());
    }

    #[test]
    fn late_error_from_an_old_stream_is_ignored() {
        let (fake, mut follower) = following_headset();
        fake.unplug_headset();
        let eval = follower.evaluate(&fake);
        apply(&mut follower, &eval);
        // The torn-down headset stream reports its error after the switch.
        assert!(!follower.stream_failed(StreamKind::Microphone, HEADSET_MIC, StreamFailure::Error));
        assert_eq!(follower.evaluate(&fake), Evaluation::default());
    }

    #[test]
    fn failed_device_is_used_again_once_cleared() {
        let (fake, mut follower) = following_headset();
        follower.stream_failed(StreamKind::Microphone, HEADSET_MIC, StreamFailure::NoFrames);
        let eval = follower.evaluate(&fake);
        apply(&mut follower, &eval);
        assert_eq!(follower.active(StreamKind::Microphone), Some(LAPTOP_MIC));

        // Windows reports a change for the headset (or the retry wait ran out).
        follower.clear_failed(StreamKind::Microphone);
        let eval = follower.evaluate(&fake);
        assert_eq!(eval.switches.len(), 1);
        assert_eq!(eval.switches[0].to, HEADSET_MIC);
        assert_eq!(eval.switches[0].reason, SwitchReason::DefaultChanged);
    }

    #[test]
    fn failed_mark_does_not_override_a_new_working_default() {
        let (fake, mut follower) = following_headset();
        follower.stream_failed(StreamKind::Microphone, HEADSET_MIC, StreamFailure::Error);
        let eval = follower.evaluate(&fake);
        apply(&mut follower, &eval);

        // The user picks the Yeti as default.
        fake.set(
            StreamKind::Microphone,
            &[LAPTOP_MIC, HEADSET_MIC, USB_MIC],
            Some(USB_MIC),
        );
        let eval = follower.evaluate(&fake);
        assert_eq!(eval.switches.len(), 1);
        assert_eq!(eval.switches[0].to, USB_MIC);
    }

    #[test]
    fn fallback_skips_loopback_inputs() {
        let fake = FakeDevices::new(
            &["Stereo Mix (Realtek(R) Audio)", HEADSET_MIC, LAPTOP_MIC],
            HEADSET_MIC,
            &[SPEAKERS],
            SPEAKERS,
        );
        let mut follower = DeviceFollower::new(
            true,
            None,
            Some(HEADSET_MIC.into()),
            true,
            None,
            Some(SPEAKERS.into()),
        );
        follower.stream_failed(StreamKind::Microphone, HEADSET_MIC, StreamFailure::NoFrames);
        let eval = follower.evaluate(&fake);
        assert_eq!(eval.switches.len(), 1);
        assert_eq!(eval.switches[0].to, LAPTOP_MIC);
    }

    #[test]
    fn repairs_double_encoded_danish_device_names() {
        assert_eq!(
            repair_double_utf8("Mikrofon pÃ¥ headset (Jabra Link 390)"),
            "Mikrofon på headset (Jabra Link 390)"
        );
        assert_eq!(
            repair_double_utf8("HÃ¸jttalere (Senary Audio)"),
            "Højttalere (Senary Audio)"
        );
        // Uppercase Ø is byte 0x98 in the second position: a cp1252 character.
        assert_eq!(repair_double_utf8("Ã˜ret"), "Øret");
    }

    #[test]
    fn leaves_correct_names_alone() {
        for name in [
            "Mikrofon på headset",
            "Højttalere",
            "Speakers (Realtek(R) Audio)",
            "マイク",
        ] {
            assert_eq!(repair_double_utf8(name), name);
        }
    }

    // ---- following the device a meeting app plays to ----

    fn speakers_default_with_headset() -> (FakeDevices, DeviceFollower) {
        let fake = FakeDevices::new(
            &[LAPTOP_MIC, HEADSET_MIC],
            LAPTOP_MIC,
            &[SPEAKERS, HEADSET_OUT],
            SPEAKERS,
        );
        let follower = DeviceFollower::new(
            true,
            None,
            Some(LAPTOP_MIC.into()),
            true,
            None,
            Some(SPEAKERS.into()),
        );
        (fake, follower)
    }

    #[test]
    fn loopback_moves_to_the_playback_device_and_microphone_stays() {
        let (fake, mut follower) = speakers_default_with_headset();
        assert!(follower.set_playback_device(Some(HEADSET_OUT)));
        let eval = follower.evaluate(&fake);
        assert_eq!(
            eval.switches,
            vec![SwitchAction {
                kind: StreamKind::System,
                from: Some(SPEAKERS.into()),
                to: HEADSET_OUT.into(),
                reason: SwitchReason::PlaybackFollowed,
            }]
        );
    }

    #[test]
    fn loopback_returns_to_default_when_playback_clears() {
        let (fake, mut follower) = speakers_default_with_headset();
        follower.set_playback_device(Some(HEADSET_OUT));
        let eval = follower.evaluate(&fake);
        apply(&mut follower, &eval);
        assert!(follower.set_playback_device(None));
        let eval = follower.evaluate(&fake);
        assert_eq!(eval.switches.len(), 1);
        assert_eq!(eval.switches[0].to, SPEAKERS);
        assert_eq!(eval.switches[0].reason, SwitchReason::DefaultChanged);
    }

    #[test]
    fn playback_device_that_is_gone_falls_back_to_default() {
        let (fake, mut follower) = speakers_default_with_headset();
        follower.set_playback_device(Some(HEADSET_OUT));
        let eval = follower.evaluate(&fake);
        apply(&mut follower, &eval);
        fake.set(StreamKind::System, &[SPEAKERS], Some(SPEAKERS));
        let eval = follower.evaluate(&fake);
        assert_eq!(eval.switches.len(), 1);
        assert_eq!(eval.switches[0].to, SPEAKERS);
        assert_eq!(eval.switches[0].reason, SwitchReason::ActiveDisappeared);
    }

    #[test]
    fn user_picked_output_wins_over_playback() {
        let fake = FakeDevices::new(
            &[LAPTOP_MIC],
            LAPTOP_MIC,
            &[SPEAKERS, HEADSET_OUT, "USB DAC"],
            SPEAKERS,
        );
        let mut follower = DeviceFollower::new(
            true,
            None,
            Some(LAPTOP_MIC.into()),
            true,
            Some("USB DAC".into()),
            Some("USB DAC".into()),
        );
        follower.set_playback_device(Some(HEADSET_OUT));
        assert_eq!(follower.evaluate(&fake), Evaluation::default());
    }

    #[test]
    fn microphone_ignores_playback_device() {
        let (fake, mut follower) = speakers_default_with_headset();
        follower.set_playback_device(Some(HEADSET_OUT));
        let eval = follower.evaluate(&fake);
        assert!(eval.switches.iter().all(|s| s.kind == StreamKind::System));
    }

    #[test]
    fn failed_playback_target_keeps_the_old_stream_and_is_skipped() {
        let (fake, mut follower) = speakers_default_with_headset();
        follower.set_playback_device(Some(HEADSET_OUT));
        let delay = follower.target_open_failed(StreamKind::System, HEADSET_OUT);
        assert_eq!(delay, retry_delay(1));
        assert_eq!(follower.active(StreamKind::System), Some(SPEAKERS));
        assert_eq!(follower.evaluate(&fake), Evaluation::default());
        follower.clear_failed(StreamKind::System);
        assert_eq!(follower.evaluate(&fake).switches.len(), 1);
    }

    #[test]
    fn set_playback_device_reports_changes_only() {
        let (_fake, mut follower) = speakers_default_with_headset();
        assert!(!follower.set_playback_device(None));
        assert!(follower.set_playback_device(Some(HEADSET_OUT)));
        assert!(!follower.set_playback_device(Some(HEADSET_OUT)));
        assert_eq!(follower.playback_device(), Some(HEADSET_OUT));
    }
}
