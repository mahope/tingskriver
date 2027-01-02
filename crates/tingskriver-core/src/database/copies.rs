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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseCopy {
    pub folder: PathBuf,
    pub kind: CopyKind,
    /// Local time.
    pub taken: NaiveDateTime,
    pub bytes: u64,
}

/// The copies in the data folder, newest first. Blocking.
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
        // Not followed when it is a link.
        let folder = entry.metadata()?;
        if !folder.is_dir() {
            continue;
        }
        let taken = folder.created().or_else(|_| folder.modified())?;
        let mut bytes = 0;
        for file in fs::read_dir(entry.path())? {
            bytes += file?.metadata()?.len();
        }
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
        let mut found: Vec<_> = copies.iter().map(|c| (c.bytes, c.kind)).collect();
        found.sort_by_key(|(bytes, _)| *bytes);
        assert_eq!(
            found,
            [(200, CopyKind::FailedOpen), (300, CopyKind::BeforeUpgrade)]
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
        assert_eq!(list(dir.path()).unwrap().len(), 1);
        assert!(root.join("min egen mappe").exists());
        assert!(dir.path().join("meeting_minutes.sqlite").exists());
    }
}
