//! Starting the recorder from a copy outside the installed folder.
//!
//! An update replaces Velopack's `current` folder and first ends every
//! program running from the install folder. So the recorder is copied to
//! `<bin_root>/<version>-<stamp>/` and runs from there, with that folder as
//! its working directory (an open directory cannot be replaced either). The
//! stamp is the size and time of the file, so a rebuilt recorder with the same
//! version gets a folder of its own and never overwrites a running one.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::{LOCK_FILE, RECORDER_EXE};

/// How the app starts a recorder with a given instance name. The flag turns
/// true when the process has exited.
pub type Launcher = Arc<dyn Fn(&str) -> io::Result<Arc<AtomicBool>> + Send + Sync>;

/// The recorder that belongs to this app.
#[derive(Clone, Debug)]
pub struct Installed {
    /// Next to the app's executable.
    pub source: PathBuf,
    /// Where the copies go.
    pub bin_root: PathBuf,
    pub data_dir: PathBuf,
}

impl Installed {
    /// `None` when there is no recorder next to this executable (a developer
    /// build of the app alone).
    pub fn find(data_dir: &Path, default_data_dir: bool) -> Option<Installed> {
        let source = std::env::current_exe().ok()?.parent()?.join(RECORDER_EXE);
        if !source.is_file() {
            return None;
        }
        // Programs belong in the local profile, not in the roaming one. A test
        // folder keeps everything together.
        let bin_root = if default_data_dir {
            default_bin_root()?
        } else {
            super::state_dir(data_dir).join("bin")
        };
        Some(Installed {
            source,
            bin_root,
            data_dir: data_dir.to_path_buf(),
        })
    }

    pub fn launcher(self) -> Launcher {
        Arc::new(move |instance| {
            let exe = self.prepare()?;
            let mut command = Command::new(&exe);
            command
                .arg("--data-dir")
                .arg(&self.data_dir)
                .args(["--instance", instance]);
            // Elsewhere a folder in use can be replaced, and the recordings
            // folder may be relative to the app's.
            if let Some(dir) = exe.parent().filter(|_| cfg!(windows)) {
                command.current_dir(dir);
            }
            spawn_detached(command)
        })
    }

    /// The copy to run, made now if it is missing.
    #[allow(clippy::disallowed_methods)] // On a blocking thread.
    pub fn prepare(&self) -> io::Result<PathBuf> {
        let meta = std::fs::metadata(&self.source)?;
        let modified = meta
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let folder = format!(
            "{}-{:x}-{:x}",
            env!("CARGO_PKG_VERSION"),
            meta.len(),
            modified.as_secs()
        );
        let dir = self.bin_root.join(&folder);
        let exe = dir.join(RECORDER_EXE);
        if !std::fs::metadata(&exe).is_ok_and(|copy| copy.len() == meta.len()) {
            std::fs::create_dir_all(&dir)?;
            let tmp = dir.join(format!("{}.tmp", std::process::id()));
            std::fs::copy(&self.source, &tmp)?;
            std::fs::rename(&tmp, &exe)?;
            log::info!("Recorder: prepared {folder}");
        }
        self.remove_old(&folder);
        Ok(exe)
    }

    /// Remove copies of other versions, unless a recorder runs.
    #[allow(clippy::disallowed_methods)] // On a blocking thread.
    fn remove_old(&self, keep: &str) {
        let lock = super::state_dir(&self.data_dir).join(LOCK_FILE);
        let running = std::fs::File::open(lock).is_ok_and(|file| file.try_lock_shared().is_err());
        if running {
            return;
        }
        let Ok(entries) = std::fs::read_dir(&self.bin_root) else {
            return;
        };
        for entry in entries.flatten() {
            // Only folders that hold a recorder; never anything else.
            if entry.file_name() != keep && entry.path().join(RECORDER_EXE).is_file() {
                if let Err(e) = std::fs::remove_dir_all(entry.path()) {
                    log::debug!("Recorder: an old copy stays for now: {e}");
                }
            }
        }
    }
}

/// `%LOCALAPPDATA%\dk.mahoje.tingskriver\recorder` on Windows.
pub fn default_bin_root() -> Option<PathBuf> {
    crate::paths::local_data_dir().map(|dir| dir.join("recorder").join("bin"))
}

/// Uninstall: remove the copies. One that still records stays.
#[allow(clippy::disallowed_methods)] // The uninstall hook, a few files.
pub fn remove_copies() -> io::Result<()> {
    let Some(root) = default_bin_root() else {
        return Ok(());
    };
    match std::fs::remove_dir_all(root) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Start `command` so that it outlives this process.
pub fn spawn_detached(mut command: Command) -> io::Result<Arc<AtomicBool>> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own group: Ctrl+C in the app's terminal is not for it.
        command.process_group(0);
    }
    #[cfg(windows)]
    let mut child = {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
        // A job that ends with the app must not take the recorder along. Not
        // every job allows leaving it.
        command.creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB);
        match command.spawn() {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                command.creation_flags(flags);
                command.spawn()?
            }
            other => other?,
        }
    };
    #[cfg(not(windows))]
    let mut child = command.spawn()?;
    let exited = Arc::new(AtomicBool::new(false));
    let flag = exited.clone();
    std::thread::Builder::new()
        .name("tingskriver-recorder-wait".into())
        .spawn(move || {
            let _ = child.wait();
            flag.store(true, Ordering::SeqCst);
        })?;
    Ok(exited)
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    #[test]
    fn the_copy_survives_a_replaced_app_folder_and_old_ones_go() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("current");
        std::fs::create_dir(&current).unwrap();
        let installed = Installed {
            source: current.join(RECORDER_EXE),
            bin_root: dir.path().join("bin"),
            data_dir: dir.path().join("data"),
        };
        std::fs::write(&installed.source, b"version 1").unwrap();
        let first = installed.prepare().unwrap();
        assert!(!first.starts_with(&current));
        assert_eq!(installed.prepare().unwrap(), first);

        // The update replaces `current`; a recorder still runs.
        std::fs::remove_dir_all(&current).unwrap();
        std::fs::create_dir(&current).unwrap();
        std::fs::write(&installed.source, b"version 2, longer").unwrap();
        let state = super::super::state_dir(&installed.data_dir);
        std::fs::create_dir_all(&state).unwrap();
        let lock = std::fs::File::create(state.join(LOCK_FILE)).unwrap();
        lock.lock().unwrap();
        let foreign = installed.bin_root.join("notes");
        std::fs::create_dir(&foreign).unwrap();
        let second = installed.prepare().unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read(&first).unwrap(), b"version 1");
        assert_eq!(std::fs::read(&second).unwrap(), b"version 2, longer");

        lock.unlock().unwrap();
        installed.prepare().unwrap();
        assert!(!first.exists() && second.exists() && foreign.exists());
    }
}
