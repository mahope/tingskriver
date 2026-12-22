//! Start, pause, resume and stop, wherever the recording runs.
//!
//! The button, the tray, MCP and the command line all come through here. A
//! host that has a recorder process returns its [`RecordingControl`] from
//! `AppHost::recording_control`; without one, core records in this process.

use std::future::Future;
use std::pin::Pin;

use super::client::{RemoteRecorder, StartError};
use crate::audio::recording_commands::{self as local, RecordingArgs, RecordingSnapshot};
use crate::host::HostHandle;

pub type CoreFuture<T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send>>;

pub struct RecordingControl {
    remote: RemoteRecorder,
}

impl RecordingControl {
    pub fn new(remote: RemoteRecorder) -> RecordingControl {
        RecordingControl { remote }
    }

    pub fn remote(&self) -> &RemoteRecorder {
        &self.remote
    }

    pub fn snapshot(&self) -> RecordingSnapshot {
        if local::is_recording_now() {
            local::recording_snapshot()
        } else {
            self.remote.snapshot()
        }
    }

    async fn start(&self, app: HostHandle, title: Option<String>) -> Result<(), String> {
        if local::is_recording_now() {
            return Err("Recording already in progress".into());
        }
        match self.remote.start(&app, title.clone()).await {
            Ok(()) => Ok(()),
            Err(StartError::Refused(error)) => Err(error),
            // Recording matters more than surviving an update.
            Err(StartError::Unavailable(error)) => {
                log::warn!("The recorder process is not available ({error}); recording in the app");
                local::start_recording_with_meeting_name(app, title).await
            }
        }
    }
}

pub(crate) async fn stop_in_process(app: HostHandle) -> Result<(), String> {
    let args = RecordingArgs {
        save_path: String::new(),
    };
    local::stop_recording(app, args).await.map(|_| ())
}

/// Start a recording with the devices chosen in the settings.
pub async fn start(app: HostHandle, title: Option<String>) -> Result<(), String> {
    match app.recording_control() {
        Some(control) => control.start(app, title).await,
        None => local::start_recording_with_meeting_name(app, title).await,
    }
}

pub async fn pause(app: HostHandle) -> Result<(), String> {
    match app.recording_control() {
        Some(control) if !local::is_recording_now() => control.remote.pause().await,
        _ => local::pause_recording(app).await,
    }
}

pub async fn resume(app: HostHandle) -> Result<(), String> {
    match app.recording_control() {
        Some(control) if !local::is_recording_now() => control.remote.resume().await,
        _ => local::resume_recording(app).await,
    }
}

/// Stop and save; returns when the audio is on disk. Does nothing when
/// nothing records.
pub async fn stop(app: HostHandle) -> Result<(), String> {
    match app.recording_control() {
        Some(control) if !local::is_recording_now() => control.remote.stop().await,
        _ => stop_in_process(app).await,
    }
}

/// Whether something records, and whether it is paused; leaves the levels.
pub fn state(app: &HostHandle) -> (bool, bool) {
    if local::is_recording_now() {
        return (true, local::is_paused_now());
    }
    app.recording_control()
        .map(|control| control.remote.state())
        .unwrap_or_default()
}

/// The current recording. Levels are the highest since the last call.
pub fn snapshot(app: &HostHandle) -> RecordingSnapshot {
    match app.recording_control() {
        Some(control) => control.snapshot(),
        None => local::recording_snapshot(),
    }
}
