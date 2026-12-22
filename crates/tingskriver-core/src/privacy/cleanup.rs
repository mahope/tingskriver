//! The job that removes meeting audio when its retention time is up. It builds
//! the inventory for [`super::retention`] and is deliberately careful: audio
//! goes only when the meeting has a finished transcript and nothing is using
//! or still needs the files. Text, summary and notes are never touched.
use super::retention::{self, AudioFile, AudioRetention, DeletionReport, MeetingRetention};
use crate::audio::AUDIO_EXTENSIONS;
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How often the host runs the job.
pub const INTERVAL: Duration = Duration::from_secs(10 * 60);

/// The audio files of a meeting folder: the mixed or imported `audio.*` and
/// the separate tracks. Only regular files directly in the folder.
#[allow(clippy::disallowed_methods)] // Runs on the blocking pool.
fn audio_files(folder: &Path) -> Vec<(PathBuf, SystemTime)> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let stem = path.file_stem()?.to_str()?;
            let extension = path.extension()?.to_str()?.to_ascii_lowercase();
            let is_audio = matches!(stem, "audio" | "microphone" | "system")
                && AUDIO_EXTENSIONS.contains(&extension.as_str());
            // `file_type` does not follow links.
            if !is_audio || !entry.file_type().ok()?.is_file() {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((path, modified))
        })
        .collect()
}

/// The files of a folder that may be considered at all: a Tingskriver meeting
/// folder (`metadata.json`) without raw tracks, which are kept exactly when
/// the recording is unfinished or its final files did not verify.
#[allow(clippy::disallowed_methods)] // Runs on the blocking pool.
fn candidates(folder: &Path) -> Vec<(PathBuf, SystemTime)> {
    if !folder.join("metadata.json").is_file()
        || folder.join(crate::audio::finalize::RAW_DIR).exists()
    {
        return Vec::new();
    }
    audio_files(folder)
}

/// Something is reading or writing meeting audio right now.
fn audio_in_use() -> bool {
    crate::audio::recording_commands::is_recording_now()
        || crate::audio::finalize::is_finalizing()
        || crate::audio::retranscription::is_retranscription_in_progress()
        || crate::audio::import::is_import_in_progress()
}

/// Folders whose meetings all have a transcript and no unfinished or failed
/// transcription job, with the latest time one of them was created.
async fn finished_folders(pool: &SqlitePool) -> Result<HashMap<String, SystemTime>, sqlx::Error> {
    let has_jobs: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='transcription_jobs')",
    )
    .fetch_one(pool)
    .await?;
    let unfinished_job = if has_jobs {
        "EXISTS(SELECT 1 FROM transcription_jobs j WHERE j.meeting_id = m.id AND j.status != 'completed')"
    } else {
        "0"
    };
    let rows: Vec<(String, chrono::DateTime<chrono::Utc>, bool)> = sqlx::query_as(&format!(
        "SELECT m.folder_path, m.created_at,
                EXISTS(SELECT 1 FROM transcripts t WHERE t.meeting_id = m.id)
                AND NOT {unfinished_job}
         FROM meetings m WHERE m.folder_path IS NOT NULL AND m.folder_path != ''"
    ))
    .fetch_all(pool)
    .await?;
    let mut folders: HashMap<String, Option<SystemTime>> = HashMap::new();
    for (folder, created, finished) in rows {
        let created = SystemTime::from(created);
        let slot = folders.entry(folder).or_insert(Some(created));
        *slot = match (*slot, finished) {
            (Some(other), true) => Some(other.max(created)),
            _ => None,
        };
    }
    Ok(folders
        .into_iter()
        .filter_map(|(folder, created)| Some((folder, created?)))
        .collect())
}

/// Delete the meeting audio that is due. The age counts from the newest of the
/// meeting's creation and the file's last change, so an imported old file does
/// not vanish the moment it arrives.
///
/// `busy` includes [`audio_in_use`]; tests pass their own, since the real one
/// sees every other test in the process.
async fn delete_due(
    pool: &SqlitePool,
    keep: MeetingRetention,
    now: SystemTime,
    busy: impl Fn() -> bool,
) -> Result<DeletionReport, String> {
    let failed = || crate::strings::privacy::CLEANUP_FAILED.to_string();
    let policy = AudioRetention::Meeting(keep);
    if policy.duration().is_none() || busy() {
        return Ok(DeletionReport::default());
    }
    let folders = finished_folders(pool).await.map_err(|_| {
        log::warn!("Audio retention: the meetings could not be read; nothing deleted");
        failed()
    })?;
    let files = tokio::task::spawn_blocking(move || {
        folders
            .into_iter()
            .flat_map(|(folder, created)| {
                candidates(Path::new(&folder))
                    .into_iter()
                    .map(move |(path, modified)| AudioFile {
                        path,
                        completed_at: modified.max(created),
                        retention: policy,
                    })
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|_| failed())?;
    // A recording or a new transcription may have started while we looked.
    if busy() {
        return Ok(DeletionReport::default());
    }
    Ok(retention::execute(retention::plan(&files, now)).await)
}

/// Run the job with the saved setting. An unreadable setting deletes nothing.
///
/// `other_app` says whether the Tauri app runs. It shares the recordings, and
/// [`audio_in_use`] only sees this process, so nothing is deleted beside it:
/// `None` means that audio may be due and the job must run again later.
pub async fn run(
    dir: &Path,
    pool: &SqlitePool,
    other_app: fn() -> bool,
) -> Result<Option<DeletionReport>, String> {
    let dir = dir.to_path_buf();
    let settings = tokio::task::spawn_blocking(move || super::settings::load(&dir))
        .await
        .map_err(|_| crate::strings::privacy::CLEANUP_FAILED.to_string())??;
    let keep = settings.meeting_audio;
    if AudioRetention::Meeting(keep).duration().is_some() && other_app() {
        return Ok(None);
    }
    delete_due(pool, keep, SystemTime::now(), || {
        audio_in_use() || other_app()
    })
    .await
    .map(Some)
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    async fn database() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        // The queue creates its own table, with more columns than the job reads.
        sqlx::raw_sql("CREATE TABLE transcription_jobs (meeting_id TEXT, status TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        pool
    }

    async fn meeting(pool: &SqlitePool, root: &Path, id: &str, transcript: bool) -> PathBuf {
        let folder = root.join(id);
        std::fs::create_dir_all(&folder).unwrap();
        for name in [
            "metadata.json",
            "audio.mp4",
            "microphone.m4a",
            "system.m4a",
            "transcript.json",
            "notes.md",
        ] {
            std::fs::write(folder.join(name), b"synthetic").unwrap();
        }
        sqlx::query(
            "INSERT INTO meetings (id, title, created_at, updated_at, folder_path)
             VALUES (?, 'Syntetisk møde', ?, ?, ?)",
        )
        .bind(id)
        .bind(chrono::Utc::now())
        .bind(chrono::Utc::now())
        .bind(folder.to_str().unwrap())
        .execute(pool)
        .await
        .unwrap();
        if transcript {
            sqlx::query(
                "INSERT INTO transcripts (id, meeting_id, transcript, timestamp) VALUES (?, ?, 'x', '')",
            )
                .bind(format!("t-{id}"))
                .bind(id)
                .execute(pool)
                .await
                .unwrap();
        }
        folder
    }

    #[tokio::test]
    async fn only_finished_meetings_lose_their_audio_and_keep_their_text() {
        let root = tempfile::tempdir().unwrap();
        let pool = database().await;
        let done = meeting(&pool, root.path(), "done", true).await;
        let silent = meeting(&pool, root.path(), "no-transcript", false).await;
        let pending = meeting(&pool, root.path(), "pending", true).await;
        sqlx::query("INSERT INTO transcription_jobs VALUES ('pending', 'pending')")
            .execute(&pool)
            .await
            .unwrap();
        let raw = meeting(&pool, root.path(), "raw", true).await;
        std::fs::create_dir(raw.join(crate::audio::finalize::RAW_DIR)).unwrap();
        let foreign = meeting(&pool, root.path(), "foreign", true).await;
        std::fs::remove_file(foreign.join("metadata.json")).unwrap();

        let soon = SystemTime::now() + 6 * DAY;
        let report = delete_due(&pool, MeetingRetention::Days7, soon, || false)
            .await
            .unwrap();
        assert_eq!(report.deleted, 0);
        let never = delete_due(
            &pool,
            MeetingRetention::Never,
            SystemTime::now() + 999 * DAY,
            || false,
        )
        .await
        .unwrap();
        assert_eq!(never.deleted, 0);

        let later = SystemTime::now() + 8 * DAY;
        let report = delete_due(&pool, MeetingRetention::Days7, later, || false)
            .await
            .unwrap();
        assert_eq!((report.deleted, report.failed), (3, 0));
        for name in ["audio.mp4", "microphone.m4a", "system.m4a"] {
            assert!(!done.join(name).exists(), "{name}");
            for kept in [&silent, &pending, &raw, &foreign] {
                assert!(kept.join(name).exists(), "{name} in {}", kept.display());
            }
        }
        // Nothing goes while something uses the audio.
        let busy = meeting(&pool, root.path(), "busy", true).await;
        let report = delete_due(&pool, MeetingRetention::Immediately, later, || true)
            .await
            .unwrap();
        assert_eq!(report.deleted, 0);
        assert!(busy.join("audio.mp4").exists());
        assert!(done.join("transcript.json").exists());
        assert!(done.join("notes.md").exists());
    }

    /// The Tauri app may be retranscribing the same recording.
    #[tokio::test]
    async fn nothing_is_deleted_beside_the_old_app() {
        let root = tempfile::tempdir().unwrap();
        let pool = database().await;
        let done = meeting(&pool, root.path(), "done", true).await;
        let choose = |meeting_audio| {
            crate::privacy::settings::update(root.path(), |s| s.meeting_audio = meeting_audio)
                .unwrap()
        };
        choose(MeetingRetention::Immediately);
        let report = run(root.path(), &pool, || true).await.unwrap();
        assert!(report.is_none());
        assert!(done.join("audio.mp4").exists());
        // Nothing to postpone when audio is kept for ever.
        choose(MeetingRetention::Never);
        assert!(run(root.path(), &pool, || true).await.unwrap().is_some());
    }
}
