//! Recording in a process of its own (issue #292).
//!
//! `tingskriver-recorder` owns capture, the writer and the recording clock.
//! The app starts one per recording, from a copy outside the folder an update
//! replaces, and talks to it over a local channel only this user can reach.
//! The app can be updated, restarted or killed meanwhile: the recorder goes
//! on, and the next app finds it ([`RemoteRecorder::attach`]).
//!
//! - [`protocol`]: the versioned messages. An app must speak the protocol of
//!   the recorder its predecessor started, so messages only ever grow.
//! - [`endpoint`]: named pipe (Windows) or Unix socket (elsewhere).
//! - [`server`]: the recorder's side, [`client`]: the app's side.
//! - [`launch`]: the copy the recorder runs from, and starting it.
//! - [`outbox`]: finished recordings no app has saved as a meeting yet.
//! - [`control`]: start, pause, resume and stop for everything in the app,
//!   wherever the recording runs.
//!
//! The final audio is encoded by the app, as before: the recorder only
//! captures and saves. Titles, paths and payloads are never logged here.

pub mod client;
pub mod control;
pub mod endpoint;
pub mod launch;
pub mod outbox;
pub mod protocol;
pub mod server;

pub use client::RemoteRecorder;
pub use control::RecordingControl;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// File name of the recorder, next to the app's executable.
pub const RECORDER_EXE: &str = if cfg!(windows) {
    "tingskriver-recorder.exe"
} else {
    "tingskriver-recorder"
};

/// Log file of the recorder in `paths::log_dir()`.
pub const LOG_FILE: &str = "tingskriver-recorder.log";

/// Where the recorder and the app find each other.
pub fn state_dir(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("recorder")
}

const ACTIVE_FILE: &str = "active.json";
pub(crate) const LOCK_FILE: &str = "recorder.lock";

/// The running recorder, written by it once it listens. A file left behind by
/// a crash does no harm: nobody answers on its endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Active {
    pub protocol: u32,
    pub version: String,
    pub pid: u32,
    pub endpoint: String,
    pub instance: String,
}

impl Active {
    #[allow(clippy::disallowed_methods)] // A small file, read on a blocking thread.
    pub fn load(state_dir: &Path) -> Option<Active> {
        let bytes = std::fs::read(state_dir.join(ACTIVE_FILE)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub(crate) fn save(&self, state_dir: &Path) -> std::io::Result<()> {
        let json = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        write_atomically(&state_dir.join(ACTIVE_FILE), &json)
    }

    /// Remove the file, unless a newer recorder has taken it over.
    #[allow(clippy::disallowed_methods)] // The recorder's last act.
    pub(crate) fn remove(&self, state_dir: &Path) {
        if Active::load(state_dir).is_some_and(|a| a.instance == self.instance) {
            let _ = std::fs::remove_file(state_dir.join(ACTIVE_FILE));
        }
    }
}

/// Create the state folder, on Unix for this user only.
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
pub(crate) fn create_state_dir(state_dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(state_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(state_dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Write next to the file and rename, so a cut never leaves half a file.
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
pub(crate) fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)
}
