//! Recordings that have ended but are not in the database yet.
//!
//! The recorder writes the `recording-stopped` payload here before anyone
//! hears of it. The app removes it when the meeting is saved, so a recording
//! that ends while no app runs (sleep, logoff) or while the app is being
//! replaced becomes a meeting at the next start.

use std::path::{Path, PathBuf};

use serde_json::Value;

#[derive(Clone, Debug)]
pub struct Outbox {
    dir: PathBuf,
}

/// The meeting folder of a `recording-stopped` payload whose audio is on disk.
pub fn saved_folder(payload: &Value) -> Option<&str> {
    let status = payload.get("audio_status").and_then(Value::as_str);
    payload
        .get("folder_path")
        .and_then(Value::as_str)
        .filter(|_| matches!(status, Some("ok" | "delvis")))
}

#[allow(clippy::disallowed_methods)] // Small files, on blocking threads.
impl Outbox {
    pub fn new(state_dir: &Path) -> Outbox {
        Outbox {
            dir: state_dir.join("finished"),
        }
    }

    pub fn store(&self, instance: &str, payload: &Value) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let json = serde_json::to_vec(payload).map_err(std::io::Error::other)?;
        super::write_atomically(&self.dir.join(format!("{instance}.json")), &json)
    }

    fn entries(&self) -> Vec<(PathBuf, Value)> {
        let Ok(dir) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut entries: Vec<_> = dir
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|path| path.extension().is_some_and(|e| e == "json"))
            .filter_map(|path| {
                match std::fs::read(&path)
                    .map_err(|e| e.to_string())
                    .and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string()))
                {
                    Ok(payload) => Some((path, payload)),
                    Err(e) => {
                        log::warn!("Recorder: a finished recording could not be read: {e}");
                        None
                    }
                }
            })
            .collect();
        entries.sort_by_key(|(path, _)| std::fs::metadata(path).and_then(|m| m.modified()).ok());
        entries
    }

    /// The payloads waiting for the app, oldest first. A recording whose
    /// folder is gone is forgotten.
    pub fn waiting(&self) -> Vec<Value> {
        let (present, gone): (Vec<_>, Vec<_>) = self.entries().into_iter().partition(|(_, p)| {
            saved_folder(p)
                .is_some_and(|folder| !matches!(Path::new(folder).try_exists(), Ok(false)))
        });
        for (path, _) in gone {
            let _ = std::fs::remove_file(path);
        }
        present.into_iter().map(|(_, payload)| payload).collect()
    }

    /// The meeting for `folder` is saved.
    pub fn remove(&self, folder: &str) {
        for (path, payload) in self.entries() {
            if saved_folder(&payload) == Some(folder) {
                if let Err(e) = std::fs::remove_file(&path) {
                    log::warn!("Recorder: a saved recording could not be ticked off: {e}");
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_finished_recording_waits_until_its_meeting_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Møde");
        std::fs::create_dir(&folder).unwrap();
        let folder = folder.to_string_lossy().into_owned();
        let payload = json!({"folder_path": folder, "meeting_name": "Møde", "audio_status": "ok"});
        let outbox = Outbox::new(dir.path());
        assert!(outbox.waiting().is_empty());
        outbox.store("a", &payload).unwrap();
        // Still there for an app that starts later.
        assert_eq!(
            Outbox::new(dir.path()).waiting(),
            std::slice::from_ref(&payload)
        );
        outbox.remove("another folder");
        assert_eq!(outbox.waiting(), [payload]);
        outbox.remove(&folder);
        assert!(outbox.waiting().is_empty());
    }

    #[test]
    fn entries_without_audio_or_folder_are_not_offered() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::new(dir.path());
        outbox
            .store(
                "a",
                &json!({"folder_path": "/findes/ikke", "audio_status": "ok"}),
            )
            .unwrap();
        std::fs::write(dir.path().join("finished/b.json"), "{halv").unwrap();
        assert!(outbox.waiting().is_empty());
        assert!(!dir.path().join("finished/a.json").exists());
        // An unreadable file is left for a person to look at.
        assert!(dir.path().join("finished/b.json").exists());
        assert_eq!(
            saved_folder(&json!({"folder_path": "/x", "audio_status": "fejlet"})),
            None
        );
    }
}
