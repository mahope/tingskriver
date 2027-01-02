//! The copies of the database in `backups`, for the settings page: the ones
//! kept before an upgrade (`upgrade_copy`) and the ones taken when the
//! database did not open (`init::backup_database`). Both hold the meetings as
//! they were then, also meetings deleted since.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, NaiveDateTime};

use super::init::BACKUP_DIR;
use super::upgrade_copy;

/// The start of the folder names `init::backup_database` makes.
pub(crate) const FAILED_PREFIX: &str = "database-";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyKind {
    /// Kept before an upgrade, so the older version can be used again.
    BeforeUpgrade,
    /// Taken because the database did not open.
    FailedOpen,
    /// The app stopped while copying. Of no use, but it holds meetings.
    Unfinished,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseCopy {
    pub folder: PathBuf,
    pub kind: CopyKind,
    /// Local time.
    pub taken: NaiveDateTime,
    /// `None` when the folder cannot be read.
    pub bytes: Option<u64>,
}

/// The size of the files in a folder.
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
fn size(folder: &Path) -> io::Result<u64> {
    let mut bytes = 0;
    for file in fs::read_dir(folder)? {
        bytes += file?.metadata()?.len();
    }
    Ok(bytes)
}

/// The copies in the data folder, newest first. One that cannot be read is
/// still listed. Blocking.
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
pub fn list(app_data_dir: &Path) -> io::Result<Vec<DatabaseCopy>> {
    let entries = match fs::read_dir(app_data_dir.join(BACKUP_DIR)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut copies = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let kind = if name.starts_with(upgrade_copy::PREFIX) {
            CopyKind::BeforeUpgrade
        } else if name.starts_with(FAILED_PREFIX) {
            CopyKind::FailedOpen
        } else {
            continue;
        };
        let kind = if name.ends_with(upgrade_copy::PARTIAL) {
            CopyKind::Unfinished
        } else {
            kind
        };
        // Not followed when it is a link.
        let folder = entry.metadata()?;
        if !folder.is_dir() {
            continue;
        }
        let taken = folder.created().or_else(|_| folder.modified())?;
        let bytes = size(&entry.path())
            .inspect_err(|e| log::warn!("Cannot read {}: {e}", entry.path().display()))
            .ok();
        copies.push(DatabaseCopy {
            folder: entry.path(),
            kind,
            taken: DateTime::<Local>::from(taken).naive_local(),
            bytes,
        });
    }
    copies.sort_by(|a, b| b.taken.cmp(&a.taken));
    Ok(copies)
}

/// Delete one copy from [`list`]. Anything else is refused. Blocking.
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
pub fn delete(app_data_dir: &Path, folder: &Path) -> io::Result<()> {
    if !list(app_data_dir)?.iter().any(|copy| copy.folder == folder) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} is not a copy of the database", folder.display()),
        ));
    }
    fs::remove_dir_all(folder)
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    #[test]
    fn lists_both_kinds_and_deletes_only_the_chosen_copy() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(list(dir.path()).unwrap(), []);
        let root = dir.path().join(BACKUP_DIR);
        for (name, size) in [
            ("before-upgrade-1-to-2", 300),
            ("database-5f0c", 200),
            ("database-77aa.partial", 50),
            ("min egen mappe", 100),
        ] {
            fs::create_dir_all(root.join(name)).unwrap();
            fs::write(
                root.join(name).join("meeting_minutes.sqlite"),
                vec![0; size],
            )
            .unwrap();
        }
        fs::write(root.join("database-note.txt"), b"a file").unwrap();
        fs::write(dir.path().join("meeting_minutes.sqlite"), b"live").unwrap();

        let copies = list(dir.path()).unwrap();
        let mut found: Vec<_> = copies.iter().map(|c| (c.bytes.unwrap(), c.kind)).collect();
        found.sort_by_key(|(bytes, _)| *bytes);
        assert_eq!(
            found,
            [
                (50, CopyKind::Unfinished),
                (200, CopyKind::FailedOpen),
                (300, CopyKind::BeforeUpgrade)
            ]
        );

        for other in [
            dir.path().to_path_buf(),
            root.clone(),
            root.join("min egen mappe"),
            root.join("before-upgrade-1-to-2").join(".."),
        ] {
            assert!(delete(dir.path(), &other).is_err(), "{}", other.display());
        }
        delete(dir.path(), &root.join("before-upgrade-1-to-2")).unwrap();
        assert_eq!(list(dir.path()).unwrap().len(), 2);
        assert!(root.join("min egen mappe").exists());
        assert!(dir.path().join("meeting_minutes.sqlite").exists());
    }

    #[cfg(unix)]
    #[test]
    fn copy_that_cannot_be_read_does_not_hide_the_others() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(BACKUP_DIR);
        for name in ["before-upgrade-1-to-2", "database-5f0c"] {
            fs::create_dir_all(root.join(name)).unwrap();
        }
        let locked = root.join("database-5f0c");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let copies = list(dir.path());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(copies.unwrap().len(), 2);
    }
}
