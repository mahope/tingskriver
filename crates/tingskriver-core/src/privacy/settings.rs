//! The user's privacy choices that are not about providers, in `privacy.json`
//! in the app data folder. "Kun lokal" stays in `providers.json`.
use super::retention::{DictationRetention, MeetingRetention};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const FILE: &str = "privacy.json";

/// Missing values keep what the app did before the settings existed:
/// dictation audio for 24 hours, meeting audio for ever.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PrivacySettings {
    pub dictation_audio: DictationRetention,
    pub meeting_audio: MeetingRetention,
    /// Private mode switches itself off after this many hours; 0 = only by hand.
    /// The mode itself is never saved.
    pub private_hours: u32,
}

/// A missing file gives the defaults. An unreadable file is an error, so the
/// caller deletes nothing rather than guessing.
#[allow(clippy::disallowed_methods)] // Small synchronous read, also used off the runtime.
pub fn load(dir: &Path) -> Result<PrivacySettings, String> {
    let unreadable = || crate::strings::privacy::SETTINGS_UNREADABLE.to_string();
    match std::fs::read(dir.join(FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| unreadable()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(PrivacySettings::default()),
        Err(_) => Err(unreadable()),
    }
}

/// Write atomically.
#[allow(clippy::disallowed_methods)] // Synchronous disk worker.
pub fn save(dir: &Path, settings: PrivacySettings) -> Result<(), String> {
    let failed = || crate::strings::privacy::SETTINGS_SAVE_FAILED.to_string();
    std::fs::create_dir_all(dir).map_err(|_| failed())?;
    let json = serde_json::to_vec_pretty(&settings).map_err(|_| failed())?;
    let tmp = dir.join(format!("{FILE}.tmp"));
    std::fs::write(&tmp, json).map_err(|_| failed())?;
    std::fs::rename(&tmp, dir.join(FILE)).map_err(|_| failed())
}

/// Change one choice on top of what is saved now, so a caller holding an older
/// copy never puts the other choices back. Returns the choices before and after.
pub fn update(
    dir: &Path,
    change: impl FnOnce(&mut PrivacySettings),
) -> Result<(PrivacySettings, PrivacySettings), String> {
    let before = load(dir)?;
    let mut after = before;
    change(&mut after);
    save(dir, after)?;
    Ok((before, after))
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    #[test]
    fn defaults_keep_the_old_behaviour_and_a_broken_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let defaults = load(dir.path()).unwrap();
        assert_eq!(defaults.dictation_audio, DictationRetention::Hours24);
        assert_eq!(defaults.meeting_audio, MeetingRetention::Never);
        let wanted = PrivacySettings {
            dictation_audio: DictationRetention::Immediately,
            meeting_audio: MeetingRetention::Days7,
            private_hours: 4,
        };
        save(dir.path(), wanted).unwrap();
        assert_eq!(load(dir.path()).unwrap(), wanted);
        update(dir.path(), |s| s.private_hours = 8).unwrap();
        assert_eq!(
            load(dir.path()).unwrap(),
            PrivacySettings {
                private_hours: 8,
                ..wanted
            }
        );
        std::fs::write(dir.path().join(FILE), b"{").unwrap();
        assert!(load(dir.path()).is_err());
        assert!(update(dir.path(), |s| s.private_hours = 1).is_err());
    }
}
