//! The user's update choices (Indstillinger > Generelt > Opdateringer) in a
//! small JSON file in the app data folder, and when the next automatic check
//! is due. Nothing here identifies the user or the machine.

use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The file in the app data folder.
pub const FILE: &str = "updates.json";

/// The first check waits until startup is long done.
pub const FIRST_CHECK_DELAY: Duration = Duration::from_secs(60);
/// After a failed check (offline, GitHub rate limit).
pub const RETRY_DELAY: Duration = Duration::from_secs(60 * 60);

/// How often the app looks for a new version by itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Frequency {
    /// At every start and every six hours while the app runs.
    #[default]
    Startup,
    Daily,
    Weekly,
}

impl Frequency {
    /// In the order of the settings page.
    pub const ALL: [Frequency; 3] = [Frequency::Startup, Frequency::Daily, Frequency::Weekly];

    fn interval(self) -> Duration {
        const HOUR: u64 = 60 * 60;
        Duration::from_secs(match self {
            Frequency::Startup => 6 * HOUR,
            Frequency::Daily => 24 * HOUR,
            Frequency::Weekly => 7 * 24 * HOUR,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Stable,
    Beta,
}

impl Channel {
    /// In the order of the settings page.
    pub const ALL: [Channel; 2] = [Channel::Stable, Channel::Beta];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateSettings {
    /// Look for updates without being asked.
    pub automatic: bool,
    pub frequency: Frequency,
    /// `None` until the user chooses: the channel of the installed version.
    pub channel: Option<Channel>,
    /// The last check that got an answer.
    pub last_check: Option<DateTime<Utc>>,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        UpdateSettings {
            automatic: true,
            frequency: Frequency::default(),
            channel: None,
            last_check: None,
        }
    }
}

/// One read-modify-write at a time: the settings page and the check that
/// notes its time write the same file.
static WRITING: Mutex<()> = Mutex::new(());

impl UpdateSettings {
    /// What to use when the file cannot be read: the user may have turned
    /// checks off, so none are made until they choose again.
    pub fn unreadable() -> Self {
        UpdateSettings {
            automatic: false,
            ..Default::default()
        }
    }

    #[allow(clippy::disallowed_methods)] // Small synchronous file, read at startup and on workers.
    pub fn load(data_dir: &Path) -> Result<Self, String> {
        let path = data_dir.join(FILE);
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{FILE}: {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{FILE}: {e}")),
        }
    }

    /// Change the saved settings and return them. A file that cannot be read
    /// is replaced, starting from [`UpdateSettings::unreadable`].
    pub fn change(data_dir: &Path, change: impl FnOnce(&mut Self)) -> Result<Self, String> {
        let _writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        let mut settings = Self::load(data_dir).unwrap_or_else(|_| Self::unreadable());
        change(&mut settings);
        settings.write(data_dir)?;
        Ok(settings)
    }

    /// Note when a check got an answer. Leaves an unreadable file alone: only
    /// the user's own choice may replace it.
    pub fn note_check(data_dir: &Path, at: DateTime<Utc>) -> Result<(), String> {
        let _writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        let mut settings = Self::load(data_dir)?;
        settings.last_check = Some(at);
        settings.write(data_dir)
    }

    #[allow(clippy::disallowed_methods)] // Called on a worker thread.
    fn write(&self, data_dir: &Path) -> Result<(), String> {
        use std::io::Write;
        let fail = |e: std::io::Error| format!("{FILE}: {e}");
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(data_dir).map_err(fail)?;
        // Write next to the file and rename, so a crash never leaves half a file.
        let temp = data_dir.join(format!("{FILE}.tmp"));
        let mut file = std::fs::File::create(&temp).map_err(fail)?;
        file.write_all(json.as_bytes()).map_err(fail)?;
        file.sync_all().map_err(fail)?;
        drop(file);
        std::fs::rename(&temp, data_dir.join(FILE)).map_err(fail)
    }

    /// With the time of the last answer this process remembers, which counts
    /// before the saved one: when the file cannot be written, the checks must
    /// still keep to the user's interval.
    pub fn with_last_check(mut self, remembered: Option<DateTime<Utc>>) -> Self {
        self.last_check = remembered.or(self.last_check);
        self
    }

    /// How long until the next automatic check; `None`: never. `first` is
    /// true until this process has made one, `failed` after a check that got
    /// no answer.
    pub fn next_check(&self, now: DateTime<Utc>, first: bool, failed: bool) -> Option<Duration> {
        if !self.automatic {
            return None;
        }
        if failed {
            return Some(RETRY_DELAY);
        }
        if first && self.frequency == Frequency::Startup {
            return Some(FIRST_CHECK_DELAY);
        }
        let interval = self.frequency.interval();
        let wait = match self.last_check {
            // A time in the future means the clock was set back: check now.
            Some(last) if last <= now => {
                interval.saturating_sub((now - last).to_std().unwrap_or_default())
            }
            _ => Duration::ZERO,
        };
        Some(wait.max(FIRST_CHECK_DELAY))
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)] // Test setup on the test thread.
mod tests {
    use super::*;

    const HOUR: Duration = Duration::from_secs(60 * 60);

    fn at(hours: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + hours * 3600, 0).unwrap()
    }

    fn settings(frequency: Frequency, last_check: Option<DateTime<Utc>>) -> UpdateSettings {
        UpdateSettings {
            frequency,
            last_check,
            ..Default::default()
        }
    }

    #[test]
    fn choices_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            UpdateSettings::load(dir.path()),
            Ok(UpdateSettings::default())
        );
        UpdateSettings::change(dir.path(), |s| {
            s.automatic = false;
            s.frequency = Frequency::Weekly;
            s.channel = Some(Channel::Beta);
        })
        .unwrap();
        UpdateSettings::note_check(dir.path(), at(0)).unwrap();
        let read = UpdateSettings::load(dir.path()).unwrap();
        assert_eq!(
            read,
            UpdateSettings {
                automatic: false,
                frequency: Frequency::Weekly,
                channel: Some(Channel::Beta),
                last_check: Some(at(0)),
            }
        );
        assert!(!dir.path().join(format!("{FILE}.tmp")).exists());
    }

    /// A damaged file must not turn checks back on behind the user's back.
    #[test]
    fn a_damaged_file_means_no_checks_until_the_user_chooses() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), "{ not json").unwrap();
        assert!(UpdateSettings::load(dir.path()).is_err());
        assert!(UpdateSettings::note_check(dir.path(), at(0)).is_err());
        assert_eq!(
            std::fs::read_to_string(dir.path().join(FILE)).unwrap(),
            "{ not json"
        );
        assert_eq!(
            UpdateSettings::unreadable().next_check(at(0), true, false),
            None
        );
        let saved = UpdateSettings::change(dir.path(), |s| s.frequency = Frequency::Daily).unwrap();
        assert!(!saved.automatic);
        assert_eq!(UpdateSettings::load(dir.path()), Ok(saved));
    }

    #[test]
    fn turned_off_never_checks() {
        for frequency in Frequency::ALL {
            let off = UpdateSettings {
                automatic: false,
                ..settings(frequency, None)
            };
            for (first, failed) in [(true, false), (false, false), (false, true)] {
                assert_eq!(off.next_check(at(0), first, failed), None);
            }
        }
    }

    #[test]
    fn startup_checks_at_every_start_and_the_others_wait_their_turn() {
        // Checked an hour ago, and the app starts again.
        let next = |f| settings(f, Some(at(-1))).next_check(at(0), true, false);
        assert_eq!(next(Frequency::Startup), Some(FIRST_CHECK_DELAY));
        assert_eq!(next(Frequency::Daily), Some(23 * HOUR));
        assert_eq!(next(Frequency::Weekly), Some((7 * 24 - 1) * HOUR));
        // Later in the same run.
        let running = settings(Frequency::Startup, Some(at(0)));
        assert_eq!(running.next_check(at(0), false, false), Some(6 * HOUR));
    }

    #[test]
    fn an_overdue_check_or_a_clock_set_back_is_due_after_startup() {
        for last in [None, Some(at(-1000)), Some(at(5))] {
            assert_eq!(
                settings(Frequency::Weekly, last).next_check(at(0), true, false),
                Some(FIRST_CHECK_DELAY)
            );
        }
    }

    /// A full disk or a write-protected file must not mean a check a minute.
    #[test]
    fn a_check_that_could_not_be_saved_still_counts() {
        let dir = tempfile::tempdir().unwrap();
        // A folder where the temporary file goes: every write fails.
        std::fs::create_dir(dir.path().join(format!("{FILE}.tmp"))).unwrap();
        assert!(UpdateSettings::note_check(dir.path(), at(0)).is_err());
        // Nothing saved, an old time, and one from before the clock was set back.
        for saved in [None, Some(at(-1000)), Some(at(5))] {
            let next = settings(Frequency::Weekly, saved)
                .with_last_check(Some(at(0)))
                .next_check(at(1), false, false);
            assert_eq!(next, Some((7 * 24 - 1) * HOUR));
        }
        // Nothing remembered: the saved time counts.
        assert_eq!(
            settings(Frequency::Daily, Some(at(-1))).with_last_check(None),
            settings(Frequency::Daily, Some(at(-1)))
        );
    }

    #[test]
    fn a_failed_check_is_tried_again_after_an_hour() {
        assert_eq!(
            settings(Frequency::Weekly, Some(at(-1))).next_check(at(0), false, true),
            Some(RETRY_DELAY)
        );
    }
}
