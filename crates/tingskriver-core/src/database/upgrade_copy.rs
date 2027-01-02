//! The copy of the database that is kept before an upgrade.
//!
//! An older Tingskriver cannot open a database that a newer one has migrated.
//! So before the first migration runs, SQLite writes a copy of the database
//! to `backups/before-upgrade-<from>-to-<to>/meeting_minutes.sqlite`, where
//! the two numbers are the newest migration in the database and in this
//! build. API keys that an old version kept in the database are left out of
//! the copy. The copy is checked before the upgrade continues, and without it
//! there is no upgrade. Finished copies are never changed here, and only
//! deleted by the user (`copies`).

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode};
use sqlx::{Connection, SqliteConnection};

use super::copies::{kind_of, CopyKind};
use super::init::{
    applied_migrations, available_space, database_size, journals_present, kind_from_io,
    kind_from_sqlx, room_for_copy, DbFailureKind, SAFETY_COPY_HEADROOM,
};
use crate::providers::migrate::{SUMMARY_KEY_COLUMNS, TRANSCRIPT_KEY_COLUMNS};

pub(crate) const PREFIX: &str = "before-upgrade-";
pub(crate) const PARTIAL: &str = ".partial";
const MB: u64 = 1024 * 1024;

/// Why there is no copy, and so no upgrade.
#[derive(Debug)]
pub(crate) struct CopyFailure {
    pub(crate) kind: DbFailureKind,
    pub(crate) detail: String,
}

impl CopyFailure {
    fn new(kind: DbFailureKind, detail: impl ToString) -> Self {
        let kind = match kind {
            // The database itself is the problem: say that instead.
            DbFailureKind::Locked | DbFailureKind::Corrupt => kind,
            DbFailureKind::DiskFull => DbFailureKind::NoRoomForUpgradeCopy,
            _ => DbFailureKind::UpgradeCopyFailed,
        };
        CopyFailure {
            kind,
            detail: detail.to_string(),
        }
    }
}

impl From<sqlx::Error> for CopyFailure {
    fn from(error: sqlx::Error) -> Self {
        Self::new(kind_from_sqlx(&error), error)
    }
}

impl From<io::Error> for CopyFailure {
    fn from(error: io::Error) -> Self {
        Self::new(kind_from_io(&error), error)
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, CopyFailure> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| CopyFailure::new(DbFailureKind::Other, e))
}

/// Copy the database when this build has migrations it lacks, and return the
/// folder with the copy. `None` when there is nothing to upgrade or nothing
/// in the database yet.
pub(crate) async fn keep_copy_before_upgrade(
    database_path: &Path,
    backup_root: &Path,
    busy_timeout: Duration,
) -> Result<Option<PathBuf>, CopyFailure> {
    let root = backup_root.to_path_buf();
    keep_copy(database_path, backup_root, busy_timeout, move || {
        available_space(&root)
    })
    .await
}

async fn keep_copy(
    database_path: &Path,
    backup_root: &Path,
    busy_timeout: Duration,
    available: impl FnOnce() -> Option<u64> + Send + 'static,
) -> Result<Option<PathBuf>, CopyFailure> {
    let known: Vec<i64> = sqlx::migrate!("./migrations")
        .iter()
        .map(|m| m.version)
        .collect();
    let up_to_date = |applied: &[i64]| known.iter().all(|version| applied.contains(version));

    match tokio::fs::metadata(database_path).await {
        Ok(file) if file.len() == 0 => return Ok(None),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    if applied_migrations(database_path)
        .await
        .is_some_and(|applied| up_to_date(&applied))
    {
        return Ok(None);
    }

    // Read-only, so closing it never folds a -wal into the database and
    // removes it, and committed changes in the -wal are still in the copy.
    // A -journal must be rolled back first, which takes write access. See
    // `applied_migrations` for `immutable`.
    let (wal, journal) = journals_present(database_path).await;
    let options = SqliteConnectOptions::new()
        .filename(database_path)
        .create_if_missing(false)
        .read_only(!journal)
        .immutable(!wal && !journal)
        .busy_timeout(busy_timeout);
    let mut source = SqliteConnection::connect_with(&options).await?;
    let result = async {
        let tables = schema(&mut source).await?;
        if tables.is_empty() {
            return Ok(None);
        }
        let applied: Vec<i64> = if tables.iter().any(|(_, name, _)| name == "_sqlx_migrations") {
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations")
                .fetch_all(&mut source)
                .await?
        } else {
            Vec::new()
        };
        if up_to_date(&applied) {
            return Ok(None);
        }
        let name = format!(
            "{PREFIX}{}-to-{}",
            applied.iter().max().unwrap_or(&0),
            known.iter().max().unwrap_or(&0)
        );

        // A start that was interrupted while copying leaves half a copy.
        let root = backup_root.to_path_buf();
        blocking(move || remove_partial_copies(&root)).await??;

        let measured = database_path.to_path_buf();
        let (needed, free) = blocking(move || (database_size(&measured), available())).await?;
        if !room_for_copy(needed, free) {
            return Err(CopyFailure::new(
                DbFailureKind::DiskFull,
                format!(
                    "{} MB must be free, {} MB is",
                    needed.saturating_add(SAFETY_COPY_HEADROOM).div_ceil(MB),
                    free.unwrap_or_default() / MB
                ),
            ));
        }

        let partial = backup_root.join(format!("{name}{PARTIAL}"));
        let copied = match write_copy(&mut source, database_path, &partial).await {
            Ok(()) => {
                let (from, root) = (partial.clone(), backup_root.to_path_buf());
                blocking(move || keep(&from, &root, &name))
                    .await
                    .and_then(|kept| kept.map_err(CopyFailure::from))
            }
            Err(e) => Err(e),
        };
        if copied.is_err() {
            // Give the space back.
            match tokio::fs::remove_dir_all(&partial).await {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    log::warn!("Could not remove {}: {e}", partial.display());
                }
                _ => {}
            }
        }
        copied.map(Some)
    }
    .await;
    let _ = source.close().await;
    if let Ok(Some(folder)) = &result {
        log::info!(
            "Copied the database to {} before upgrading it",
            folder.display()
        );
    }
    result
}

/// Have SQLite write the copy into the folder `partial`, and check it.
async fn write_copy(
    source: &mut SqliteConnection,
    database_path: &Path,
    partial: &Path,
) -> Result<(), CopyFailure> {
    let other = |detail: String| CopyFailure::new(DbFailureKind::Other, detail);
    tokio::fs::create_dir_all(partial).await?;
    let file = partial.join(database_path.file_name().unwrap_or_default());
    let target = file
        .to_str()
        .ok_or_else(|| other(format!("{} is not valid Unicode", file.display())))?;
    sqlx::query("VACUUM INTO ?")
        .bind(target)
        .execute(&mut *source)
        .await?;
    clear_keys(&file).await?;
    tokio::fs::OpenOptions::new()
        .write(true)
        .open(&file)
        .await?
        .sync_all()
        .await?;

    let options = SqliteConnectOptions::new()
        .filename(&file)
        .read_only(true)
        .immutable(true);
    let mut copy = SqliteConnection::connect_with(&options).await?;
    let checked = check_copy(source, &mut copy).await;
    let _ = copy.close().await;
    checked
}

/// Empty the API keys in the copy. Old versions kept them in the settings
/// tables as plain text; the upgrade moves them to Credential Manager, but
/// only after the copy is made. They are overwritten in the file, not only
/// taken out of the tables.
async fn clear_keys(file: &Path) -> Result<(), sqlx::Error> {
    let options = SqliteConnectOptions::new()
        .filename(file)
        .journal_mode(SqliteJournalMode::Memory)
        .pragma("secure_delete", "ON");
    let mut copy = SqliteConnection::connect_with(&options).await?;
    let result = async {
        for (table, keys) in [
            ("settings", &SUMMARY_KEY_COLUMNS[..]),
            ("transcript_settings", &TRANSCRIPT_KEY_COLUMNS[..]),
        ] {
            let columns: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info(?)")
                .bind(table)
                .fetch_all(&mut copy)
                .await?;
            for key in keys.iter().filter(|key| columns.iter().any(|c| c == *key)) {
                sqlx::query(&format!(
                    "UPDATE \"{table}\" SET \"{key}\" = NULL WHERE \"{key}\" IS NOT NULL"
                ))
                .execute(&mut copy)
                .await?;
            }
            // The custom provider has its key inside a JSON text.
            if table == "settings" && columns.iter().any(|c| c == "customOpenAIConfig") {
                sqlx::query(
                    "UPDATE settings SET customOpenAIConfig =
                         CASE WHEN json_valid(customOpenAIConfig)
                              THEN json_remove(customOpenAIConfig, '$.apiKey') END
                     WHERE customOpenAIConfig IS NOT NULL",
                )
                .execute(&mut copy)
                .await?;
            }
        }
        Ok(())
    }
    .await;
    let _ = copy.close().await;
    result
}

async fn check_copy(
    source: &mut SqliteConnection,
    copy: &mut SqliteConnection,
) -> Result<(), CopyFailure> {
    let differs = |detail: String| Err(CopyFailure::new(DbFailureKind::Other, detail));
    let found = integrity(copy).await?;
    // integrity_check also reports old rows that break a NOT NULL or CHECK
    // rule. A copy with the same rows is still a true copy.
    if found != ["ok"] && found != integrity(source).await? {
        return differs(format!("the copy is damaged: {}", found.join("; ")));
    }
    let tables = schema(source).await?;
    if schema(copy).await? != tables {
        return differs("the copy has other tables".to_string());
    }
    for (_, name, sql) in tables.iter().filter(|(kind, _, _)| kind == "table") {
        // The rows of a virtual table are in tables of their own.
        if sql.to_uppercase().starts_with("CREATE VIRTUAL") {
            continue;
        }
        let (before, after) = (rows(source, name).await?, rows(copy, name).await?);
        if before != after {
            return differs(format!("the copy has {after} rows in {name}, not {before}"));
        }
    }
    Ok(())
}

async fn integrity(connection: &mut SqliteConnection) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_all(connection)
        .await
}

/// Type, name and SQL of everything in the database.
async fn schema(
    connection: &mut SqliteConnection,
) -> Result<Vec<(String, String, String)>, sqlx::Error> {
    sqlx::query_as("SELECT type, name, COALESCE(sql, '') FROM sqlite_master ORDER BY type, name")
        .fetch_all(connection)
        .await
}

async fn rows(connection: &mut SqliteConnection, table: &str) -> Result<i64, sqlx::Error> {
    let table = table.replace('"', "\"\"");
    sqlx::query_scalar(&format!("SELECT COUNT(*) FROM \"{table}\""))
        .fetch_one(connection)
        .await
}

#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
fn remove_partial_copies(root: &Path) -> io::Result<()> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(PREFIX) && kind_of(&name) == Some(CopyKind::Unfinished) {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

/// Give the finished copy its name. A start that is repeated after a failed
/// upgrade makes the same copy again; then the one already there is used.
/// Any other copy with the name stays, and this one gets a number.
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
fn keep(partial: &Path, root: &Path, name: &str) -> io::Result<PathBuf> {
    let mut number = 1;
    loop {
        let folder = root.join(if number == 1 {
            name.to_string()
        } else {
            format!("{name}-{number}")
        });
        if !folder.try_exists()? {
            crate::file_ops::rename_with_retry(partial, &folder)?;
            return Ok(folder);
        }
        if same_files(partial, &folder)? {
            fs::remove_dir_all(partial)?;
            return Ok(folder);
        }
        number += 1;
    }
}

/// Whether every file in `new` is in `old` with the same bytes.
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
fn same_files(new: &Path, old: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(new)? {
        let entry = entry?;
        let other = old.join(entry.file_name());
        match fs::metadata(&other) {
            Ok(file) if file.len() == entry.metadata()?.len() => {}
            Ok(_) => return Ok(false),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        }
        let (mut a, mut b) = (fs::File::open(entry.path())?, fs::File::open(other)?);
        let (mut left, mut right) = (vec![0; 64 * 1024], vec![0; 64 * 1024]);
        loop {
            let read = a.read(&mut left)?;
            if read == 0 {
                break;
            }
            b.read_exact(&mut right[..read])?;
            if left[..read] != right[..read] {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    const BUSY: Duration = Duration::from_millis(200);
    const FILE: &str = "meeting_minutes.sqlite";

    async fn run(path: &Path, statements: &[&str]) {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);
        let mut db = SqliteConnection::connect_with(&options).await.unwrap();
        for sql in statements {
            sqlx::query(sql).execute(&mut db).await.unwrap();
        }
        db.close().await.unwrap();
    }

    /// A database from before the migrations, with `rows` rows of a kilobyte.
    async fn old_database(path: &Path, rows: usize) {
        run(
            path,
            &[
                "CREATE TABLE notes (id TEXT PRIMARY KEY, body TEXT)",
                &format!(
                    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {rows})
                     INSERT INTO notes SELECT 'note-' || i, hex(zeroblob(512)) FROM n"
                ),
            ],
        )
        .await;
    }

    fn names(root: &Path) -> Vec<String> {
        let Ok(entries) = fs::read_dir(root) else {
            return Vec::new();
        };
        entries
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[tokio::test]
    async fn too_little_space_stops_before_anything_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let (db, root) = (dir.path().join(FILE), dir.path().join("backups"));
        old_database(&db, 3).await;
        let before = fs::read(&db).unwrap();

        let failure = keep_copy(&db, &root, BUSY, || Some(100 * MB))
            .await
            .unwrap_err();

        assert_eq!(failure.kind, DbFailureKind::NoRoomForUpgradeCopy);
        assert_eq!(failure.detail, "513 MB must be free, 100 MB is");
        assert!(names(&root).is_empty());
        assert_eq!(fs::read(&db).unwrap(), before);
    }

    /// CI mounts a tiny disk for this one and looks for the line it prints.
    /// Free space is reported as unknown, so SQLite itself meets the full
    /// disk.
    #[tokio::test]
    async fn disk_that_runs_full_while_copying_leaves_no_half_copy() {
        let Some(small_disk) = std::env::var_os("TINGSKRIVER_TEST_SMALL_DISK") else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let (db, root) = (
            dir.path().join(FILE),
            PathBuf::from(small_disk).join("backups"),
        );
        old_database(&db, 4000).await;
        let before = fs::read(&db).unwrap();

        let failure = keep_copy(&db, &root, BUSY, || None).await.unwrap_err();

        assert_eq!(
            failure.kind,
            DbFailureKind::NoRoomForUpgradeCopy,
            "{failure:?}"
        );
        assert!(names(&root).is_empty(), "{:?}", names(&root));
        assert_eq!(fs::read(&db).unwrap(), before);
        println!("the disk ran full: {}", failure.detail);
    }

    #[tokio::test]
    async fn backup_folder_that_cannot_be_made_stops_the_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        let (db, root) = (dir.path().join(FILE), dir.path().join("backups"));
        old_database(&db, 1).await;
        fs::write(&root, b"a file, not a folder").unwrap();

        let failure = keep_copy(&db, &root, BUSY, || None).await.unwrap_err();

        assert_eq!(failure.kind, DbFailureKind::UpgradeCopyFailed);
    }

    #[tokio::test]
    async fn same_database_gives_one_copy_and_a_changed_one_gives_another() {
        let dir = tempfile::tempdir().unwrap();
        let (db, root) = (dir.path().join(FILE), dir.path().join("backups"));
        old_database(&db, 3).await;
        let first = keep_copy(&db, &root, BUSY, || None).await.unwrap().unwrap();
        let bytes = fs::read(first.join(FILE)).unwrap();
        let again = keep_copy(&db, &root, BUSY, || None).await.unwrap().unwrap();
        assert_eq!(again, first);
        assert_eq!(names(&root).len(), 1, "{:?}", names(&root));

        // Back on the older version, a note is added, and then the upgrade
        // runs again: the first copy stays as it is.
        run(
            &db,
            &["INSERT INTO notes VALUES ('ny', 'skrevet bagefter')"],
        )
        .await;
        let second = keep_copy(&db, &root, BUSY, || None).await.unwrap().unwrap();
        assert_ne!(second, first);
        assert_eq!(names(&root).len(), 2, "{:?}", names(&root));
        assert_eq!(fs::read(first.join(FILE)).unwrap(), bytes);
    }

    #[tokio::test]
    async fn copy_with_a_missing_row_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (db, short) = (dir.path().join(FILE), dir.path().join("short.sqlite"));
        old_database(&db, 3).await;
        fs::copy(&db, &short).unwrap();
        run(&short, &["DELETE FROM notes WHERE id = 'note-2'"]).await;
        let open = |path| SqliteConnectOptions::new().filename(path);
        let mut source = SqliteConnection::connect_with(&open(&db)).await.unwrap();
        let mut copy = SqliteConnection::connect_with(&open(&short)).await.unwrap();

        let failure = check_copy(&mut source, &mut copy).await.unwrap_err();

        assert_eq!(failure.detail, "the copy has 2 rows in notes, not 3");
    }
}
