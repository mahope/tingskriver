//! Where Tingskriver keeps its files, independent of the UI framework.
//!
//! The folders match what the Tauri app gets from its path resolver for the
//! identifier `dk.mahoje.tingskriver`, so every UI reads the same database,
//! models and logs.

use std::path::{Path, PathBuf};

/// The application identifier (Tauri's `identifier`).
pub const APP_ID: &str = "dk.mahoje.tingskriver";

/// The database file inside [`app_data_dir`].
pub const DATABASE_FILE: &str = "meeting_minutes.sqlite";

/// `%APPDATA%\dk.mahoje.tingskriver` on Windows, the platform's data
/// directory elsewhere (Tauri's `app_data_dir`).
pub fn app_data_dir() -> Option<PathBuf> {
    dirs::data_dir().map(|dir| dir.join(APP_ID))
}

/// Whether `dir` is the app's own data folder ([`app_data_dir`]), also when it
/// is written another way: other capitals, a short name or a link.
///
/// The recordings are in one folder, whatever the data folder is. An app on
/// another data folder (`TINGSKRIVER_DATA_DIR`, for tests) must leave them
/// alone. Reads the disk when the paths differ.
pub fn is_own_data_dir(dir: &Path) -> bool {
    app_data_dir().is_some_and(|own| same_folder(dir, &own))
}

#[allow(clippy::disallowed_methods)] // Two lookups, at startup or on a disk worker.
fn same_folder(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
}

/// `%LOCALAPPDATA%\dk.mahoje.tingskriver` on Windows: files that belong to
/// this PC only (logs, crash dumps), not the roaming profile.
pub fn local_data_dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|dir| dir.join(APP_ID))
}

/// `%LOCALAPPDATA%\dk.mahoje.tingskriver\logs` on Windows, the platform's
/// local data directory elsewhere.
pub fn log_dir() -> Option<PathBuf> {
    local_data_dir().map(|dir| dir.join("logs"))
}

/// `%LOCALAPPDATA%\dk.mahoje.tingskriver\dumps`: crash dumps written by
/// Windows Error Reporting, see [`crate::crash_dumps`].
pub fn dump_dir() -> Option<PathBuf> {
    local_data_dir().map(|dir| dir.join("dumps"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_folder_may_be_written_another_way() {
        let root = tempfile::tempdir().unwrap();
        let (own, other) = (root.path().join("own"), root.path().join("other"));
        // Nothing exists yet, as before the first start.
        assert!(same_folder(&own, &own));
        assert!(!same_folder(&other, &own));
        std::fs::create_dir(&own).unwrap();
        std::fs::create_dir(&other).unwrap();
        assert!(same_folder(&other.join("..").join("own"), &own));
        assert!(!same_folder(&other, &own));
        #[cfg(windows)]
        assert!(same_folder(&root.path().join("OWN"), &own));
        #[cfg(unix)]
        {
            let link = root.path().join("link");
            std::os::unix::fs::symlink(&own, &link).unwrap();
            assert!(same_folder(&link, &own));
        }
    }

    #[test]
    fn folders_end_in_the_app_id() {
        if let Some(dir) = app_data_dir() {
            assert!(dir.ends_with(APP_ID));
        }
        if let Some(dir) = log_dir() {
            assert!(dir.ends_with(PathBuf::from(APP_ID).join("logs")));
        }
        if let Some(dir) = dump_dir() {
            assert!(dir.ends_with(PathBuf::from(APP_ID).join("dumps")));
        }
    }
}
