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
    /// The app stopped while copying. Perhaps not whole, but it holds meetings.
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

/// Which kind of copy has this folder name. Only the exact names the app
/// makes: a folder the user has put in `backups` is not the app's to delete.
pub(crate) fn kind_of(name: &str) -> Option<CopyKind> {
    let (name, finished) = match name.strip_suffix(upgrade_copy::PARTIAL) {
        Some(name) => (name, false),
        None => (name, true),
    };
    let number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let kind = if let Some(versions) = name.strip_prefix(upgrade_copy::PREFIX) {
        let (from, rest) = versions.split_once("-to-")?;
        let (to, copy) = rest.split_once('-').unwrap_or((rest, "2"));
        (number(from) && number(to) && number(copy)).then_some(CopyKind::BeforeUpgrade)
    } else {
        let id = name.strip_prefix(FAILED_PREFIX)?;
        uuid::Uuid::try_parse(id)
            .is_ok_and(|uuid| uuid.to_string() == id)
            .then_some(CopyKind::FailedOpen)
    }?;
    Some(if finished { kind } else { CopyKind::Unfinished })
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
        let Some(kind) = kind_of(&name) else {
            continue;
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

    const FAILED: &str = "database-5f0c1a52-7d0e-4c8b-9a53-0f5b8c2f6d11";

    #[test]
    fn only_the_apps_own_names_are_copies() {
        let upgrade = "before-upgrade-20261101120000-to-20261110120000";
        for (name, kind) in [
            (upgrade.to_string(), CopyKind::BeforeUpgrade),
            (format!("{upgrade}-2"), CopyKind::BeforeUpgrade),
            (format!("{upgrade}.partial"), CopyKind::Unfinished),
            (FAILED.to_string(), CopyKind::FailedOpen),
            (format!("{FAILED}.partial"), CopyKind::Unfinished),
        ] {
            assert_eq!(kind_of(&name), Some(kind), "{name}");
        }
        for name in [
            "database-gammel",
            "database-",
            "database-5f0c1a527d0e4c8b9a530f5b8c2f6d11",
            "database-5F0C1A52-7D0E-4C8B-9A53-0F5B8C2F6D11",
            "before-upgrade-",
            "before-upgrade-min-egen",
            "before-upgrade-1-to-",
            "before-upgrade-1-to-2-min",
            "before-upgrade-1-to-2 (kopi)",
            "min.partial",
            "",
        ] {
            assert_eq!(kind_of(name), None, "{name}");
        }
    }

    #[test]
    fn lists_both_kinds_and_deletes_only_the_chosen_copy() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(list(dir.path()).unwrap(), []);
        let root = dir.path().join(BACKUP_DIR);
        for (name, size) in [
            ("before-upgrade-1-to-2", 300),
            (FAILED, 200),
            ("before-upgrade-1-to-3.partial", 50),
            ("database-gammel", 100),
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
            root.join("database-gammel"),
            root.join("before-upgrade-1-to-2").join(".."),
        ] {
            assert!(delete(dir.path(), &other).is_err(), "{}", other.display());
        }
        delete(dir.path(), &root.join("before-upgrade-1-to-2")).unwrap();
        assert_eq!(list(dir.path()).unwrap().len(), 2);
        assert!(root
            .join("database-gammel")
            .join("meeting_minutes.sqlite")
            .exists());
        assert!(dir.path().join("meeting_minutes.sqlite").exists());
    }

    #[cfg(unix)]
    #[test]
    fn copy_that_cannot_be_read_does_not_hide_the_others() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(BACKUP_DIR);
        for name in ["before-upgrade-1-to-2", FAILED] {
            fs::create_dir_all(root.join(name)).unwrap();
        }
        let locked = root.join(FAILED);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let copies = list(dir.path());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(copies.unwrap().len(), 2);
    }
}
