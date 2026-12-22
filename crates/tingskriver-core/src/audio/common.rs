use crate::api::TranscriptSegment;
use crate::host::HostHandle;
use anyhow::Result;
use log::info;
use once_cell::sync::Lazy;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use uuid::Uuid;

static ENGINE_LIFECYCLE_LOCK: Lazy<Arc<AsyncMutex<()>>> =
    Lazy::new(|| Arc::new(AsyncMutex::new(())));

#[cfg(test)]
pub(crate) fn assert_uses_blocking_pool<F: std::future::Future>(future: F) -> F::Output {
    use std::task::Poll;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let (release, wait) = std::sync::mpsc::channel();
    let (started, ready) = std::sync::mpsc::channel();
    let blocker = runtime.spawn_blocking(move || {
        started.send(()).unwrap();
        wait.recv().unwrap();
    });
    ready.recv().unwrap();
    runtime.block_on(async {
        let mut future = std::pin::pin!(future);
        let pending = std::future::poll_fn(|cx| {
            Poll::Ready(matches!(future.as_mut().poll(cx), Poll::Pending))
        })
        .await;
        release.send(()).unwrap();
        assert!(
            pending,
            "disk operation completed outside the blocking pool"
        );
        let result = future.await;
        blocker.await.unwrap();
        result
    })
}

pub(crate) async fn acquire_engine_lifecycle_lock() -> OwnedMutexGuard<()> {
    ENGINE_LIFECYCLE_LOCK.clone().lock_owned().await
}

/// Unload the transcription engine after a batch job (import or retranscription).
/// Skips unloading if a live recording is currently in progress, since recording
/// uses the same global engine instances.
pub(crate) async fn unload_engine_after_batch(app: &HostHandle, use_parakeet: bool) {
    let _engine_lifecycle_guard = acquire_engine_lifecycle_lock().await;

    if crate::recorder_process::control::state(app).0 {
        log::info!("Skipping model unload after batch: recording in progress");
        return;
    }

    if use_parakeet {
        use crate::parakeet_engine::commands::PARAKEET_ENGINE;
        let engine = {
            let guard = PARAKEET_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().cloned()
        };
        if let Some(e) = engine {
            e.unload_model().await;
        }
    } else {
        use crate::whisper_engine::commands::WHISPER_ENGINE;
        let engine = {
            let guard = WHISPER_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().cloned()
        };
        if let Some(e) = engine {
            e.unload_model().await;
        }
    }
}

/// Create transcript segments from transcription results.
/// Each tuple is (text, start_ms, end_ms) on the original audio clock.
pub(crate) fn create_transcript_segments(
    transcripts: &[(String, f64, f64)],
) -> Vec<TranscriptSegment> {
    transcripts
        .iter()
        .map(|(text, start_ms, end_ms)| {
            let start_seconds = start_ms / 1000.0;
            let end_seconds = end_ms / 1000.0;
            let duration = end_seconds - start_seconds;

            TranscriptSegment {
                id: format!("transcript-{}", Uuid::new_v4()),
                text: text.trim().to_string(),
                timestamp: chrono::Utc::now().to_rfc3339(),
                audio_start_time: Some(start_seconds),
                audio_end_time: Some(end_seconds),
                duration: Some(duration),
            }
        })
        .collect()
}

/// Write transcripts.json to a meeting folder (atomic write with temp file)
pub(crate) async fn write_transcripts_json(
    folder: &Path,
    segments: Vec<TranscriptSegment>,
) -> Result<()> {
    let folder = folder.to_path_buf();
    tokio::task::spawn_blocking(move || {
        #[allow(clippy::disallowed_methods)]
        fn blocking(folder: &Path, segments: &[TranscriptSegment]) -> Result<()> {
            let transcript_path = folder.join("transcripts.json");
            let temp_path = folder.join(".transcripts.json.tmp");

            let json = serde_json::json!({
                "version": "1.0",
                "last_updated": chrono::Utc::now().to_rfc3339(),
                "total_segments": segments.len(),
                "segments": segments.iter().enumerate().map(|(i, s)| {
                    serde_json::json!({
                        "id": s.id,
                        "text": s.text,
                        "timestamp": s.timestamp,
                        "audio_start_time": s.audio_start_time,
                        "audio_end_time": s.audio_end_time,
                        "duration": s.duration,
                        "sequence_id": i
                    })
                }).collect::<Vec<_>>()
            });

            let json_string = serde_json::to_string_pretty(&json)?;
            std::fs::write(&temp_path, &json_string)?;
            std::fs::rename(&temp_path, &transcript_path)?;

            info!(
                "Wrote transcripts.json with {} segments to {}",
                segments.len(),
                transcript_path.display()
            );
            Ok(())
        }
        blocking(&folder, &segments)
    })
    .await?
}

/// Split near quiet windows, retaining one second of shared boundary context.
/// `max_samples` is a hard provider limit, including overlap.
pub(crate) fn split_segment_at_silence(
    segment: &crate::audio::vad::SpeechSegment,
    max_samples: usize,
) -> Vec<crate::audio::vad::SpeechSegment> {
    const RATE: usize = 16000;
    const WINDOW: usize = RATE / 10;
    assert!(max_samples > RATE, "chunk limit must exceed the overlap");
    let total = segment.samples.len();
    if total <= max_samples {
        return vec![segment.clone()];
    }
    let ms_per_sample = (segment.end_timestamp_ms - segment.start_timestamp_ms) / total as f64;
    let mut result = Vec::new();
    let mut pos = 0;
    while pos < total {
        let limit = (pos + max_samples).min(total);
        let mut end = limit;
        if limit < total {
            // Search before the limit so context never exceeds the provider budget.
            let search_start = limit.saturating_sub(3 * RATE).max(pos + RATE + WINDOW);
            let mut best_energy = 0.02f64.powi(2);
            for start in (search_start..limit.saturating_sub(WINDOW)).step_by(RATE / 100) {
                let energy = segment.samples[start..start + WINDOW]
                    .iter()
                    .map(|s| f64::from(*s).powi(2))
                    .sum::<f64>()
                    / WINDOW as f64;
                if energy < best_energy {
                    best_energy = energy;
                    end = start + WINDOW / 2;
                }
            }
        }
        result.push(crate::audio::vad::SpeechSegment {
            samples: segment.samples[pos..end].to_vec(),
            start_timestamp_ms: segment.start_timestamp_ms + pos as f64 * ms_per_sample,
            end_timestamp_ms: segment.start_timestamp_ms + end as f64 * ms_per_sample,
            confidence: segment.confidence,
        });
        if end == total {
            break;
        }
        pos = end - RATE;
    }
    result
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_engine_lifecycle_lock_serializes_acquirers() {
        let guard = acquire_engine_lifecycle_lock().await;
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (acquired_tx, mut acquired_rx) = tokio::sync::oneshot::channel();
        let waiter = tokio::spawn(async {
            started_tx.send(()).unwrap();
            let _guard = acquire_engine_lifecycle_lock().await;
            acquired_tx.send(()).unwrap();
        });

        started_rx.await.unwrap();
        assert!(acquired_rx.try_recv().is_err());
        drop(guard);

        acquired_rx.await.unwrap();
        waiter.await.unwrap();
    }
}
