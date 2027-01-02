//! An app on another data folder leaves the user's unfinished recordings alone.
//!
//! Linux only: there the folders can be moved with environment variables, and
//! this file is a process of its own. Windows runs the same code.
#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Every file with its content and time.
fn state(folder: &Path) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime)> {
    let mut found = BTreeMap::new();
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.append(&mut state(&path));
        } else {
            let written = std::fs::metadata(&path).unwrap().modified().unwrap();
            let bytes = std::fs::read(&path).unwrap();
            found.insert(path, (bytes, written));
        }
    }
    found
}

/// A meeting that was stopped, but whose sound was never finished.
fn unfinished_meeting(recordings: &Path) -> PathBuf {
    let raw = recordings.join("Opdigtet").join(".checkpoints");
    std::fs::create_dir_all(&raw).unwrap();
    let samples = vec![0u8; 96_000];
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + samples.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    for (value, bytes) in [
        (16u32, 4),
        (1, 2),
        (1, 2),
        (48_000, 4),
        (96_000, 4),
        (2, 2),
        (16, 2),
    ] {
        wav.extend_from_slice(&value.to_le_bytes()[..bytes]);
    }
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    wav.extend_from_slice(&samples);
    std::fs::write(raw.join("microphone_000.wav"), wav).unwrap();
    std::fs::write(
        raw.join("tracks.json"),
        r#"{"version": 1, "sample_rate": 48000, "complete": true, "tracks": [
            {"kind": "microphone", "offset_samples": 0, "segments": ["microphone_000.wav"]}]}"#,
    )
    .unwrap();
    raw
}

#[test]
fn another_data_folder_leaves_unfinished_recordings_alone() {
    let home =
        std::env::temp_dir().join(format!("tingskriver-other-folder-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let config = home.join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("user-dirs.dirs"),
        "XDG_DOCUMENTS_DIR=\"$HOME/Documents\"\n",
    )
    .unwrap();
    std::env::set_var("HOME", &home);
    std::env::set_var("XDG_CONFIG_HOME", &config);
    std::env::set_var("XDG_DATA_HOME", home.join("data"));
    let recordings = tingskriver_core::audio::get_default_recordings_folder();
    assert!(recordings.starts_with(&home), "the folders were not moved");
    let raw = unfinished_meeting(&recordings);
    assert_eq!(
        tingskriver_core::audio::finalize::pending_finalize_folders(&recordings).len(),
        1
    );
    let before = state(&recordings);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    tingskriver_core::runtime::set_handle(runtime.handle().clone());
    let start = |data: PathBuf| tingskriver_host::Host::start(data, runtime.handle().clone());

    let host = start(home.join("another folder"));
    std::thread::sleep(Duration::from_secs(2));
    assert!(state(&recordings) == before, "the recording was changed");
    drop(host);

    // The same meeting is finished on the app's own folder, so the wait above
    // was for something that does happen. The app writes meanwhile, so only
    // look for what it leaves: a count of attempts, or no raw tracks.
    let _host = start(tingskriver_core::paths::app_data_dir().unwrap());
    let started = Instant::now();
    while raw.exists() && !raw.join("finalize_attempts").exists() {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "{} was never finished",
            raw.display()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = std::fs::remove_dir_all(&home);
}
