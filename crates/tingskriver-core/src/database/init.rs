//! Opening the database at startup without taking the app down.
//!
//! [`DbInitError`] says why the database did not open, in a form both UIs
//! can show on an error page: the kind (locked, corrupt, disk full, failed
//! migration), the technical detail, the database file, the backup copy and
//! the log file. Before anything else happens to a database that failed to
//! open, [`backup_database`] copies it (with its `-wal` and `-shm` files) to
//! a backup folder. Nothing here ever deletes the `-wal` or `-shm` files: a
//! WAL holds committed transactions that are not in the main file yet.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

/// The backup folder inside the app data folder.
pub const BACKUP_DIR: &str = "backups";

/// How long a connection waits for another connection's lock before it
/// gives up with "database is locked".
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// What the error page needs besides the kind of failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DbFailureInfo {
    /// The technical error (English, from SQLite or the OS).
    pub detail: String,
    /// The database file that failed to open.
    pub database_path: PathBuf,
    /// The folder with the copy taken before anything else happened, when
    /// one was taken.
    pub backup_path: Option<PathBuf>,
    /// The application log, when logging to a file works.
    pub log_path: Option<PathBuf>,
}

/// Why the database did not open.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize)]
#[serde(tag = "kind", content = "info", rename_all = "snake_case")]
pub enum DbInitError {
    /// Another process (or connection) holds a lock on the file.
    #[error("database is locked by another program: {}", .0.detail)]
    Locked(DbFailureInfo),
    /// The file is not a database or is damaged.
    #[error("database file is corrupt: {}", .0.detail)]
    Corrupt(DbFailureInfo),
    /// No room left on the disk.
    #[error("disk is full: {}", .0.detail)]
    DiskFull(DbFailureInfo),
    /// The schema could not be brought up to date.
    #[error("database migration failed: {}", .0.detail)]
    Migration(DbFailureInfo),
    /// The database was written by a newer Tingskriver than this one. It is
    /// left untouched.
    #[error("database was created by a newer version: {}", .0.detail)]
    NewerDatabase(DbFailureInfo),
    /// The copy kept before an upgrade does not fit on the disk. The
    /// upgrade has not started.
    #[error("no room for a copy of the database before the upgrade: {}", .0.detail)]
    NoRoomForUpgradeCopy(DbFailureInfo),
    /// The copy kept before an upgrade could not be made or checked. The
    /// upgrade has not started.
    #[error("could not copy the database before the upgrade: {}", .0.detail)]
    UpgradeCopyFailed(DbFailureInfo),
    /// Anything else: no access to the folder, file cannot be created, ...
    #[error("database could not be opened: {}", .0.detail)]
    Other(DbFailureInfo),
}

/// The kind of failure without its details.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DbFailureKind {
    Locked,
    Corrupt,
    DiskFull,
    Migration,
    /// The database has migrations this build does not know.
    NewerDatabase,
    /// Not enough free space for the copy kept before an upgrade.
    NoRoomForUpgradeCopy,
    /// The copy kept before an upgrade could not be made or checked.
    UpgradeCopyFailed,
    Other,
}

impl DbInitError {
    pub fn new(kind: DbFailureKind, info: DbFailureInfo) -> Self {
        match kind {
            DbFailureKind::Locked => Self::Locked(info),
            DbFailureKind::Corrupt => Self::Corrupt(info),
            DbFailureKind::DiskFull => Self::DiskFull(info),
            DbFailureKind::Migration => Self::Migration(info),
            DbFailureKind::NewerDatabase => Self::NewerDatabase(info),
            DbFailureKind::NoRoomForUpgradeCopy => Self::NoRoomForUpgradeCopy(info),
            DbFailureKind::UpgradeCopyFailed => Self::UpgradeCopyFailed(info),
            DbFailureKind::Other => Self::Other(info),
        }
    }

    pub fn kind(&self) -> DbFailureKind {
        match self {
            Self::Locked(_) => DbFailureKind::Locked,
            Self::Corrupt(_) => DbFailureKind::Corrupt,
            Self::DiskFull(_) => DbFailureKind::DiskFull,
            Self::Migration(_) => DbFailureKind::Migration,
            Self::NewerDatabase(_) => DbFailureKind::NewerDatabase,
            Self::NoRoomForUpgradeCopy(_) => DbFailureKind::NoRoomForUpgradeCopy,
            Self::UpgradeCopyFailed(_) => DbFailureKind::UpgradeCopyFailed,
            Self::Other(_) => DbFailureKind::Other,
        }
    }

    pub fn info(&self) -> &DbFailureInfo {
        match self {
            Self::Locked(info)
            | Self::Corrupt(info)
            | Self::DiskFull(info)
            | Self::Migration(info)
            | Self::NewerDatabase(info)
            | Self::NoRoomForUpgradeCopy(info)
            | Self::UpgradeCopyFailed(info)
            | Self::Other(info) => info,
        }
    }

    fn info_mut(&mut self) -> &mut DbFailureInfo {
        match self {
            Self::Locked(info)
            | Self::Corrupt(info)
            | Self::DiskFull(info)
            | Self::Migration(info)
            | Self::NewerDatabase(info)
            | Self::NoRoomForUpgradeCopy(info)
            | Self::UpgradeCopyFailed(info)
            | Self::Other(info) => info,
        }
    }

    pub fn detail(&self) -> &str {
        &self.info().detail
    }

    pub fn database_path(&self) -> &Path {
        &self.info().database_path
    }

    pub fn backup_path(&self) -> Option<&Path> {
        self.info().backup_path.as_deref()
    }

    pub fn log_path(&self) -> Option<&Path> {
        self.info().log_path.as_deref()
    }

    pub(crate) fn set_backup_path(&mut self, path: Option<PathBuf>) {
        self.info_mut().backup_path = path;
    }

    /// Plain Danish explanation for the error page.
    pub fn summary_da(&self) -> &'static str {
        match self.kind() {
            DbFailureKind::Locked => "Databasen er låst af et andet program.",
            DbFailureKind::Corrupt => "Databasefilen er beskadiget.",
            DbFailureKind::DiskFull => "Disken er fuld.",
            DbFailureKind::Migration => "Databasen kunne ikke opdateres til den nye version.",
            DbFailureKind::NewerDatabase => {
                "Databasen er oprettet af en nyere Tingskriver. Opdatér Tingskriver."
            }
            DbFailureKind::NoRoomForUpgradeCopy => {
                "Der er ikke plads til en kopi af dine møder før opdateringen."
            }
            DbFailureKind::UpgradeCopyFailed => {
                "Tingskriver kunne ikke tage en kopi af dine møder før opdateringen."
            }
            DbFailureKind::Other => "Databasen kunne ikke åbnes.",
        }
    }

    /// What the user can do about it, in Danish.
    pub fn advice_da(&self) -> &'static str {
        match self.kind() {
            DbFailureKind::Locked => {
                "Luk andre vinduer med Tingskriver og programmer, der har databasen åben, og start Tingskriver igen."
            }
            DbFailureKind::Corrupt if self.backup_path().is_none() => {
                "Dine optagelser ligger stadig som lydfiler, men der kunne ikke oprettes en kopi af databasen. Send logfilen til udvikleren, før du sletter noget."
            }
            DbFailureKind::Corrupt => {
                "Dine optagelser ligger stadig som lydfiler, og der er taget en kopi af databasen. Send logfilen til udvikleren, før du sletter noget."
            }
            DbFailureKind::DiskFull => "Frigør plads på disken, og start Tingskriver igen.",
            DbFailureKind::Migration if self.backup_path().is_none() => {
                "Der kunne ikke oprettes en kopi af databasen. Send logfilen til udvikleren, før du sletter noget."
            }
            DbFailureKind::Migration => {
                "Der er taget en kopi af databasen. Send logfilen til udvikleren."
            }
            DbFailureKind::NewerDatabase => {
                "Dine møder er urørte, og databasen er ikke ændret. Installér den nyeste Tingskriver, og start den igen. Du kan også bruge en ældre kopi fra mappen med sikkerhedskopier, hvis du bevidst har rullet tilbage."
            }
            DbFailureKind::NoRoomForUpgradeCopy => {
                "Dine møder er urørte, og databasen er ikke opdateret. Frigør plads på disken, og start Tingskriver igen."
            }
            DbFailureKind::UpgradeCopyFailed => {
                "Dine møder er urørte, og databasen er ikke opdateret. Start Tingskriver igen. Sker det igen, så send logfilen til udvikleren."
            }
            DbFailureKind::Other => {
                "Tjek at mappen ikke er skrivebeskyttet, og start Tingskriver igen. Sker det igen, så send logfilen til udvikleren."
            }
        }
    }

    /// Whether a copy of the database is taken before the error is shown.
    /// Not for a lock (the file is fine, and Windows may refuse to read it)
    /// or a full disk (the copy would make it worse).
    pub fn wants_backup(&self) -> bool {
        matches!(
            self.kind(),
            DbFailureKind::Corrupt | DbFailureKind::Migration | DbFailureKind::Other
        )
    }
}

// SQLite primary result codes (the low byte of an extended code).
const SQLITE_PERM: i64 = 3;
const SQLITE_BUSY: i64 = 5;
const SQLITE_LOCKED: i64 = 6;
const SQLITE_CORRUPT: i64 = 11;
const SQLITE_FULL: i64 = 13;
const SQLITE_NOTADB: i64 = 26;

/// The kind of failure for a SQLite result code (primary or extended).
pub fn kind_from_sqlite_code(code: i64) -> Option<DbFailureKind> {
    match code & 0xff {
        SQLITE_BUSY | SQLITE_LOCKED => Some(DbFailureKind::Locked),
        SQLITE_CORRUPT | SQLITE_NOTADB => Some(DbFailureKind::Corrupt),
        SQLITE_FULL => Some(DbFailureKind::DiskFull),
        SQLITE_PERM => Some(DbFailureKind::Other),
        _ => None,
    }
}

/// The kind of failure for an OS error while reading or writing files.
pub fn kind_from_io(error: &io::Error) -> DbFailureKind {
    match error.raw_os_error() {
        // ENOSPC (Linux/macOS), ERROR_HANDLE_DISK_FULL, ERROR_DISK_FULL (Windows)
        #[cfg(unix)]
        Some(28) => DbFailureKind::DiskFull,
        #[cfg(windows)]
        Some(39) | Some(112) => DbFailureKind::DiskFull,
        // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION (Windows)
        #[cfg(windows)]
        Some(32) | Some(33) => DbFailureKind::Locked,
        _ => DbFailureKind::Other,
    }
}

/// The kind of failure for an error from sqlx while connecting or querying.
pub fn kind_from_sqlx(error: &sqlx::Error) -> DbFailureKind {
    match error {
        sqlx::Error::Database(db) => db
            .code()
            .and_then(|code| code.parse::<i64>().ok())
            .and_then(kind_from_sqlite_code)
            .unwrap_or_else(|| kind_from_message(db.message())),
        sqlx::Error::Io(io) => kind_from_io(io),
        other => kind_from_message(&other.to_string()),
    }
}

/// The kind of failure for an error while running migrations. A migration
/// that fails because the file is locked, damaged or the disk is full is
/// that failure, not a migration failure.
pub fn kind_from_migrate(error: &sqlx::migrate::MigrateError) -> DbFailureKind {
    use sqlx::migrate::MigrateError;
    match error {
        // Applied in the database, unknown to this build: a newer Tingskriver.
        MigrateError::VersionMissing(_) => DbFailureKind::NewerDatabase,
        MigrateError::Execute(inner) | MigrateError::ExecuteMigration(inner, _) => {
            match kind_from_sqlx(inner) {
                DbFailureKind::Other => DbFailureKind::Migration,
                kind => kind,
            }
        }
        _ => DbFailureKind::Migration,
    }
}

/// The migration versions an existing database has applied that this build
/// does not know, see [`applied_migrations`].
pub async fn unknown_applied_migrations(database_path: &Path, known: &[i64]) -> Option<Vec<i64>> {
    let mut unknown = applied_migrations(database_path).await?;
    unknown.retain(|version| !known.contains(version));
    unknown.sort_unstable();
    Some(unknown)
}

/// Look into an existing database without changing it, and return the
/// migration versions it has applied. Opens the file read-only in the journal mode it already has (so SQLite has nothing
/// to convert) and never runs a migration. Errors (no table yet, locked,
/// damaged) give `None`: the normal open reports those with their own kind.
pub(crate) async fn applied_migrations(database_path: &Path) -> Option<Vec<i64>> {
    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode};
    use sqlx::{Connection, SqliteConnection};

    // Bytes 18 and 19 of the header are 2 for a database in WAL mode.
    let mut header = [0u8; 20];
    {
        use tokio::io::AsyncReadExt;
        let mut file = tokio::fs::File::open(database_path)
            .await
            .map_err(|error| {
                log::warn!("Cannot check database migrations (open): {error}");
            })
            .ok()?;
        file.read_exact(&mut header)
            .await
            .map_err(|error| {
                log::warn!("Cannot check database migrations (header): {error}");
            })
            .ok()?;
    }
    let mode = if header[18] == 2 {
        SqliteJournalMode::Wal
    } else {
        SqliteJournalMode::Delete
    };
    // Closed cleanly: no -wal and no -journal. Then nobody else has the file
    // open, and `immutable` reads it without SQLite creating `-shm` and
    // `-wal` next to it. With either present the file is opened normally
    // (read-only) so the committed data in them is seen.
    let (wal_present, journal_present) = journals_present(database_path).await;
    let closed_cleanly = !wal_present && !journal_present;
    let options = SqliteConnectOptions::new()
        .filename(database_path)
        .read_only(true)
        .immutable(closed_cleanly)
        .journal_mode(mode);
    let mut connection = SqliteConnection::connect_with(&options)
        .await
        .map_err(|error| {
            log::warn!("Cannot check database migrations (connect): {error}");
        })
        .ok()?;
    let applied: Result<Vec<i64>, _> = sqlx::query_scalar("SELECT version FROM _sqlx_migrations")
        .fetch_all(&mut connection)
        .await;
    let _ = connection.close().await;
    applied
        .map_err(|error| {
            log::warn!("Cannot check database migrations (query): {error}");
        })
        .ok()
}

/// Whether there is a `-wal` and a `-journal` next to the database. A failed
/// check counts as "present": the safe, non-immutable way to open it.
pub(crate) async fn journals_present(database_path: &Path) -> (bool, bool) {
    let [_, wal, _, journal] = database_files(database_path);
    (
        tokio::fs::try_exists(&wal).await.unwrap_or(true),
        tokio::fs::try_exists(&journal).await.unwrap_or(true),
    )
}

/// Last resort when an error carries no code: SQLite's own messages.
fn kind_from_message(message: &str) -> DbFailureKind {
    let lower = message.to_lowercase();
    if lower.contains("database is locked") || lower.contains("database table is locked") {
        DbFailureKind::Locked
    } else if lower.contains("not a database")
        || lower.contains("malformed")
        || lower.contains("corrupt")
    {
        DbFailureKind::Corrupt
    } else if lower.contains("disk is full") {
        DbFailureKind::DiskFull
    } else {
        DbFailureKind::Other
    }
}

/// The database file, the two files SQLite keeps next to it in WAL mode
/// and the rollback journal.
pub fn database_files(database_path: &Path) -> [PathBuf; 4] {
    let with_suffix = |suffix: &str| {
        let mut path = database_path.as_os_str().to_owned();
        path.push(suffix);
        PathBuf::from(path)
    };
    [
        database_path.to_path_buf(),
        with_suffix("-wal"),
        with_suffix("-shm"),
        with_suffix("-journal"),
    ]
}

/// Whether the last session left a `-wal` or `-journal` with content behind,
/// i.e. ended without closing the database (a crash). A clean shutdown
/// checkpoints the WAL and SQLite removes it.
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
pub fn has_leftover_journal(database_path: &Path) -> bool {
    let [_, wal, _, journal] = database_files(database_path);
    [wal, journal]
        .iter()
        .any(|file| fs::metadata(file).map(|m| m.len() > 0).unwrap_or(false))
}

/// Copy the database file and its `-wal`, `-shm` and `-journal` files to a
/// new folder in `backup_root`. Returns the folder, or `None` when there is
/// no database file to copy. Each call makes a fresh copy, including journals.
pub fn backup_database(database_path: &Path, backup_root: &Path) -> io::Result<Option<PathBuf>> {
    Ok(copy_database(database_path, backup_root)?.map(|(folder, _)| folder))
}

/// [`backup_database`], and whether this call made the copy.
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
fn copy_database(database_path: &Path, backup_root: &Path) -> io::Result<Option<(PathBuf, bool)>> {
    match fs::metadata(database_path) {
        Ok(_) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let folder = backup_root.join(format!(
        "{}{}",
        super::copies::FAILED_PREFIX,
        uuid::Uuid::new_v4()
    ));

    // Copy into a temporary folder and rename it at the end, so a copy that
    // fails halfway (full disk) is never mistaken for a complete backup.
    let partial = backup_root.join(format!(
        "{}{}",
        folder.file_name().unwrap_or_default().to_string_lossy(),
        super::upgrade_copy::PARTIAL
    ));
    if partial.exists() {
        fs::remove_dir_all(&partial)?;
    }
    fs::create_dir_all(&partial)?;
    let copied = database_files(database_path)
        .iter()
        .filter(|file| file.exists())
        .try_for_each(|file| match file.file_name() {
            Some(name) => fs::copy(file, partial.join(name)).map(|_| ()),
            None => Ok(()),
        })
        .and_then(|()| crate::file_ops::rename_with_retry(&partial, &folder));
    if let Err(e) = copied {
        // Give the space back now: on a full disk the half copy is what
        // stands between the user and the next recording.
        if let Err(cleanup) = fs::remove_dir_all(&partial) {
            log::warn!("Could not remove {}: {}", partial.display(), cleanup);
        }
        return Err(e);
    }
    Ok(Some((folder, true)))
}

/// Total size of the database file and its journals.
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
pub(crate) fn database_size(database_path: &Path) -> u64 {
    database_files(database_path)
        .iter()
        .filter_map(|file| fs::metadata(file).ok())
        .map(|m| m.len())
        .sum()
}

/// Free space kept after a safety copy, so the copy never takes the last
/// room a recording or SQLite itself needs.
pub(crate) const SAFETY_COPY_HEADROOM: u64 = 512 * 1024 * 1024;

/// Whether a copy of `needed` bytes fits on a disk with `available` bytes
/// free. Unknown free space allows the copy; a failing copy is cleaned up.
pub(crate) fn room_for_copy(needed: u64, available: Option<u64>) -> bool {
    available.map_or(true, |available| {
        needed
            .checked_add(SAFETY_COPY_HEADROOM)
            .is_some_and(|wanted| wanted <= available)
    })
}

/// Free bytes on the disk that holds `path`: the disk with the longest
/// mount point that `path` lies under.
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
pub(crate) fn available_space(path: &Path) -> Option<u64> {
    let path = path.ancestors().find_map(|p| fs::canonicalize(p).ok())?;
    let disks = sysinfo::Disks::new_with_refreshed_list();
    disks
        .list()
        .iter()
        .filter_map(|disk| {
            // Windows canonical paths use verbatim prefixes (\\?\); mount
            // points must use the same representation before comparison.
            let mount = fs::canonicalize(disk.mount_point()).ok()?;
            path.starts_with(&mount)
                .then(|| (mount.as_os_str().len(), disk.available_space()))
        })
        .max_by_key(|(length, _)| *length)
        .map(|(_, available)| available)
}

/// A copy taken before opening a database that was not closed cleanly.
pub(crate) struct SafetyCopy {
    folder: PathBuf,
    created: bool,
}

impl SafetyCopy {
    pub(crate) fn folder(&self) -> &Path {
        &self.folder
    }

    /// The database opened: the copy is not needed. Only a copy made by
    /// this start is removed, never an earlier backup.
    #[allow(clippy::disallowed_methods)] // Synchronous disk worker.
    pub(crate) fn discard(self) {
        if self.created {
            if let Err(e) = fs::remove_dir_all(&self.folder) {
                log::warn!("Could not remove {}: {}", self.folder.display(), e);
            }
        }
    }
}

/// Copy the database before opening it when the last session left a
/// journal behind. SQLite replays a rollback journal, and checkpoints a WAL
/// into the main file when the connection closes, even when the open then
/// fails, so a copy taken after the failure would no longer show the files
/// as they were.
pub(crate) fn backup_before_open(database_path: &Path, backup_root: &Path) -> Option<SafetyCopy> {
    if !has_leftover_journal(database_path) {
        return None;
    }
    let needed = database_size(database_path);
    let available = available_space(backup_root);
    if !room_for_copy(needed, available) {
        log::warn!(
            "Not copying {} before opening: {} bytes needed, {} bytes free",
            database_path.display(),
            needed,
            available.unwrap_or_default()
        );
        return None;
    }
    match copy_database(database_path, backup_root) {
        Ok(Some((folder, created))) => {
            log::info!(
                "The database was not closed cleanly; copied it to {} before opening",
                folder.display()
            );
            Some(SafetyCopy { folder, created })
        }
        Ok(None) => None,
        Err(e) => {
            log::warn!(
                "Could not copy {} before opening: {}",
                database_path.display(),
                e
            );
            None
        }
    }
}

/// Take the backup an error asks for, log the outcome and record the
/// folder in the error. A failing backup is logged and never hides the
/// original error.
pub(crate) fn backup_after_failure(error: &mut DbInitError, backup_root: &Path) {
    if !error.wants_backup() {
        return;
    }
    match backup_database(error.database_path(), backup_root) {
        Ok(Some(folder)) => {
            log::warn!(
                "Copied the database that failed to open to {}",
                folder.display()
            );
            error.set_backup_path(Some(folder));
        }
        Ok(None) => {}
        Err(e) => log::error!(
            "Could not copy {} to {}: {}",
            error.database_path().display(),
            backup_root.display(),
            e
        ),
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    fn info(detail: &str) -> DbFailureInfo {
        DbFailureInfo {
            detail: detail.to_string(),
            database_path: PathBuf::from("meeting_minutes.sqlite"),
            backup_path: None,
            log_path: None,
        }
    }

    #[test]
    fn sqlite_codes_map_to_kinds() {
        assert_eq!(kind_from_sqlite_code(5), Some(DbFailureKind::Locked));
        assert_eq!(kind_from_sqlite_code(6), Some(DbFailureKind::Locked));
        // SQLITE_BUSY_SNAPSHOT is an extended code of SQLITE_BUSY.
        assert_eq!(
            kind_from_sqlite_code(5 | (2 << 8)),
            Some(DbFailureKind::Locked)
        );
        assert_eq!(kind_from_sqlite_code(11), Some(DbFailureKind::Corrupt));
        assert_eq!(kind_from_sqlite_code(26), Some(DbFailureKind::Corrupt));
        assert_eq!(kind_from_sqlite_code(13), Some(DbFailureKind::DiskFull));
        assert_eq!(kind_from_sqlite_code(1), None);
    }

    #[test]
    fn messages_without_codes_are_recognised() {
        assert_eq!(
            kind_from_message("database disk image is malformed"),
            DbFailureKind::Corrupt
        );
        assert_eq!(
            kind_from_message("file is not a database"),
            DbFailureKind::Corrupt
        );
        assert_eq!(
            kind_from_message("database is locked"),
            DbFailureKind::Locked
        );
        assert_eq!(
            kind_from_message("database or disk is full"),
            DbFailureKind::DiskFull
        );
        assert_eq!(kind_from_message("something else"), DbFailureKind::Other);
    }

    #[cfg(unix)]
    #[test]
    fn no_space_is_a_full_disk() {
        let error = io::Error::from_raw_os_error(28);
        assert_eq!(kind_from_io(&error), DbFailureKind::DiskFull);
        let error = io::Error::from_raw_os_error(13);
        assert_eq!(kind_from_io(&error), DbFailureKind::Other);
    }

    #[test]
    fn messages_keep_the_words_the_gpui_error_page_looks_for() {
        // tingskriver-app classifies by these words in the Display text.
        let cases = [
            (DbFailureKind::Locked, "locked"),
            (DbFailureKind::Corrupt, "corrupt"),
            (DbFailureKind::DiskFull, "disk is full"),
            (DbFailureKind::Migration, "migrat"),
            (DbFailureKind::NoRoomForUpgradeCopy, "no room for a copy"),
            (
                DbFailureKind::UpgradeCopyFailed,
                "could not copy the database before the upgrade",
            ),
        ];
        for (kind, word) in cases {
            let error = DbInitError::new(kind, info("x"));
            assert!(error.to_string().contains(word), "{error}");
            assert_eq!(error.kind(), kind);
        }
    }

    #[test]
    fn locks_and_full_disks_are_not_copied() {
        assert!(!DbInitError::new(DbFailureKind::Locked, info("x")).wants_backup());
        assert!(!DbInitError::new(DbFailureKind::DiskFull, info("x")).wants_backup());
        assert!(!DbInitError::new(DbFailureKind::NoRoomForUpgradeCopy, info("x")).wants_backup());
        assert!(!DbInitError::new(DbFailureKind::UpgradeCopyFailed, info("x")).wants_backup());
        assert!(DbInitError::new(DbFailureKind::Corrupt, info("x")).wants_backup());
        assert!(DbInitError::new(DbFailureKind::Migration, info("x")).wants_backup());
    }

    #[test]
    fn newer_database_is_not_copied_and_says_so_in_danish() {
        let error = DbInitError::new(DbFailureKind::NewerDatabase, info("x"));
        assert!(!error.wants_backup());
        assert_eq!(
            error.summary_da(),
            "Databasen er oprettet af en nyere Tingskriver. Opdatér Tingskriver."
        );
        assert_eq!(error.kind(), DbFailureKind::NewerDatabase);
        let json = serde_json::to_value(&error).unwrap();
        assert_eq!(json["kind"], "newer_database");
        let missing = sqlx::migrate::MigrateError::VersionMissing(1);
        assert_eq!(kind_from_migrate(&missing), DbFailureKind::NewerDatabase);
    }

    /// The GPUI app recognizes this refusal from the error text in the
    /// detail (`DbFailure::from_error`); keep the two in step.
    #[test]
    fn newer_database_error_text_is_what_the_app_matches() {
        let error = DbInitError::new(DbFailureKind::NewerDatabase, info("x"));
        assert!(error
            .to_string()
            .to_lowercase()
            .contains("created by a newer version"));
    }

    #[test]
    fn serializes_with_kind_for_the_ui() {
        let json = serde_json::to_value(DbInitError::Corrupt(info("bad"))).unwrap();
        assert_eq!(json["kind"], "corrupt");
        assert_eq!(json["info"]["detail"], "bad");
    }

    #[test]
    fn database_files_include_wal_and_shm() {
        let [db, wal, shm, journal] = database_files(Path::new("/x/meeting_minutes.sqlite"));
        assert_eq!(db, PathBuf::from("/x/meeting_minutes.sqlite"));
        assert_eq!(wal, PathBuf::from("/x/meeting_minutes.sqlite-wal"));
        assert_eq!(shm, PathBuf::from("/x/meeting_minutes.sqlite-shm"));
        assert_eq!(journal, PathBuf::from("/x/meeting_minutes.sqlite-journal"));
    }

    #[test]
    fn wal_changes_are_included_in_the_next_backup() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("meeting_minutes.sqlite");
        let wal = dir.path().join("meeting_minutes.sqlite-wal");
        let root = dir.path().join(BACKUP_DIR);
        fs::write(&db, b"main").unwrap();
        fs::write(&wal, b"old").unwrap();
        let first = backup_database(&db, &root).unwrap().unwrap();
        fs::write(&wal, b"new").unwrap();
        let next = backup_database(&db, &root).unwrap().unwrap();
        assert_ne!(first, next);
        assert_eq!(
            fs::read(next.join(wal.file_name().unwrap())).unwrap(),
            b"new"
        );
        assert_eq!(
            fs::read(first.join(wal.file_name().unwrap())).unwrap(),
            b"old"
        );
    }

    #[test]
    fn backup_advice_matches_the_actual_copy_result() {
        for kind in [DbFailureKind::Corrupt, DbFailureKind::Migration] {
            let mut error = DbInitError::new(kind, info("x"));
            assert!(error.advice_da().contains("kunne ikke"));
            error.set_backup_path(Some(PathBuf::from("backup")));
            assert!(error.advice_da().contains("er taget en kopi"));
        }
    }

    #[test]
    fn backup_copies_all_files_once_and_leaves_the_originals() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("meeting_minutes.sqlite");
        fs::write(&db, b"main").unwrap();
        fs::write(dir.path().join("meeting_minutes.sqlite-wal"), b"wal").unwrap();
        let root = dir.path().join(BACKUP_DIR);

        let folder = backup_database(&db, &root).unwrap().unwrap();
        assert_eq!(
            fs::read(folder.join("meeting_minutes.sqlite")).unwrap(),
            b"main"
        );
        assert_eq!(
            fs::read(folder.join("meeting_minutes.sqlite-wal")).unwrap(),
            b"wal"
        );
        assert!(!folder.join("meeting_minutes.sqlite-shm").exists());
        // The originals are untouched.
        assert!(db.exists());
        assert!(dir.path().join("meeting_minutes.sqlite-wal").exists());

        // Every attempt captures the current files.
        let again = backup_database(&db, &root).unwrap().unwrap();
        assert_ne!(again, folder);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
    }

    #[test]
    fn leftover_journals_are_detected_and_safety_copies_only_remove_their_own() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("meeting_minutes.sqlite");
        let wal = dir.path().join("meeting_minutes.sqlite-wal");
        let root = dir.path().join(BACKUP_DIR);
        fs::write(&db, b"main").unwrap();
        assert!(!has_leftover_journal(&db));
        assert!(backup_before_open(&db, &root).is_none());
        fs::write(&wal, b"").unwrap();
        assert!(!has_leftover_journal(&db), "an empty WAL is a clean state");
        fs::write(&wal, b"frames").unwrap();
        assert!(has_leftover_journal(&db));

        let copy = backup_before_open(&db, &root).unwrap();
        let folder = copy.folder().to_path_buf();
        assert_eq!(
            fs::read(folder.join("meeting_minutes.sqlite-wal")).unwrap(),
            b"frames"
        );
        copy.discard();
        assert!(!folder.exists());

        // A backup from an earlier failure of the same file state stays.
        let earlier = backup_database(&db, &root).unwrap().unwrap();
        let copy = backup_before_open(&db, &root).unwrap();
        assert_ne!(copy.folder(), earlier);
        copy.discard();
        assert!(earlier.exists());
        assert!(wal.exists(), "the WAL itself is never touched");
    }

    #[test]
    fn a_failed_copy_leaves_no_partial_folder() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("meeting_minutes.sqlite");
        fs::write(&db, b"main").unwrap();
        // A folder where the WAL should be: the main file copies, the WAL
        // copy fails halfway through the backup.
        fs::create_dir(dir.path().join("meeting_minutes.sqlite-wal")).unwrap();
        let root = dir.path().join(BACKUP_DIR);

        assert!(backup_database(&db, &root).is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        assert!(db.exists());
    }

    #[test]
    fn safety_copy_needs_room_for_the_files_and_headroom() {
        assert!(room_for_copy(10, None));
        assert!(room_for_copy(10, Some(10 + SAFETY_COPY_HEADROOM)));
        assert!(!room_for_copy(10, Some(9 + SAFETY_COPY_HEADROOM)));
        assert!(!room_for_copy(u64::MAX, Some(u64::MAX)));
    }

    #[test]
    fn free_space_is_found_for_a_folder_that_does_not_exist_yet() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join(BACKUP_DIR).join("x");
        assert!(!missing.exists());
        // Containers may list no disks; then the copy is simply allowed.
        if !sysinfo::Disks::new_with_refreshed_list().list().is_empty() {
            assert!(available_space(dir.path()).is_some());
            assert!(available_space(&missing).is_some());
        }
        assert!(!missing.exists());
    }

    #[test]
    fn backup_without_a_database_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("meeting_minutes.sqlite");
        assert_eq!(
            backup_database(&db, &dir.path().join(BACKUP_DIR)).unwrap(),
            None
        );
    }
}
