//! The update state machine: [`step`] takes the phase and an event and
//! returns the next phase and what the caller must do. No clock, no network,
//! no globals, so every rule is tested here.
//!
//! The rule that matters most: neither the download nor the restart starts
//! while an [`Activity`] runs. A request made then becomes
//! [`Phase::Blocked`]. When the activity ends, a waiting download starts, but
//! a waiting restart does not: the user is asked again, because the app must
//! never disappear under someone who has gone on working.

/// Work that an update must not interrupt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    /// A meeting recording runs, is paused, or is starting or stopping.
    Recording,
    /// Dictation listens or is about to insert its text.
    Dictation,
    /// The last recording is being saved, encoded or transcribed.
    Finishing,
    /// Audio or a transcript is being imported.
    Import,
}

/// What runs right now, as read from core and the recorder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Running {
    pub recording: bool,
    pub dictation: bool,
    pub finishing: bool,
    pub import: bool,
}

impl Running {
    /// The activity to name to the user, the most important one first.
    pub fn activity(self) -> Option<Activity> {
        [
            (self.recording, Activity::Recording),
            (self.dictation, Activity::Dictation),
            (self.finishing, Activity::Finishing),
            (self.import, Activity::Import),
        ]
        .into_iter()
        .find_map(|(runs, activity)| runs.then_some(activity))
    }
}

/// A version the user can update to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    /// Bytes to download; `None` when unknown.
    pub size: Option<u64>,
    /// The release notes in Markdown; empty when the package has none.
    pub notes: String,
}

/// Why a step failed, in the terms the user can act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// No connection to the update server.
    Offline,
    /// The server answered with an error (GitHub's rate limit, for one).
    Server,
    /// The downloaded package is not the one the release promised.
    Untrusted,
    /// Windows refused access to a file.
    AccessDenied,
    DiskFull,
    Other,
}

/// What was being done when it failed; "Prøv igen" repeats it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Check,
    Download,
    Restart,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Phase {
    /// No check has run in this process.
    #[default]
    Idle,
    /// This copy does not update itself (not installed, or turned off by the
    /// environment).
    Unavailable,
    Checking,
    UpToDate,
    /// The feed had no release of this app (`installer/README.md`, "Updates").
    NoReleaseFound,
    Available(Release),
    /// The user asked for `action`, but `by` runs.
    Blocked {
        release: Release,
        action: Action,
        by: Activity,
    },
    Downloading {
        release: Release,
        percent: u8,
    },
    /// Downloaded; installs at the next start or with "Genstart nu".
    Ready(Release),
    /// The app is closing to install the update.
    Restarting(Release),
    Failed {
        problem: Problem,
        action: Action,
        release: Option<Release>,
    },
}

/// The outcome of a check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    Nothing,
    EmptyFeed,
    New(Release),
    /// Already downloaded by an earlier run.
    Downloaded(Release),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    CheckRequested,
    CheckFinished(Result<Found, Problem>),
    /// "Hent og installér", with what runs at that moment.
    DownloadRequested(Option<Activity>),
    Progress(u8),
    DownloadFinished(Result<(), Problem>),
    /// "Genstart nu", with what runs at that moment.
    RestartRequested(Option<Activity>),
    /// Something started between the request and the restart.
    RestartInterrupted(Activity),
    RestartFailed(Problem),
    /// What runs has been read again (only matters while blocked).
    ActivityRead(Option<Activity>),
    /// "Genstart senere", or giving up a waiting download.
    Postponed,
    /// The user chose another channel: what was offered may not be in it.
    ChannelChanged,
}

/// What the caller does after a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Check,
    Download,
    Restart,
    /// Send [`Event::ActivityRead`] until the phase is no longer blocked.
    WatchActivity,
    /// The work that held back a restart is done: ask the user again.
    AskAboutRestart,
}

impl Phase {
    /// The release this phase is about.
    pub fn release(&self) -> Option<&Release> {
        match self {
            Phase::Available(release)
            | Phase::Blocked { release, .. }
            | Phase::Downloading { release, .. }
            | Phase::Ready(release)
            | Phase::Restarting(release) => Some(release),
            Phase::Failed { release, .. } => release.as_ref(),
            _ => None,
        }
    }

    /// Something is running that a new check must not disturb, or an update
    /// already waits for the restart.
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Phase::Checking
                | Phase::Blocked { .. }
                | Phase::Downloading { .. }
                | Phase::Restarting(_)
        )
    }
}

/// The next phase and what to do. An event that does not fit the phase (a
/// double click, a late answer) changes nothing.
pub fn step(phase: Phase, event: Event) -> (Phase, Option<Effect>) {
    use Event as E;
    match (phase, event) {
        (phase, E::CheckRequested) if !phase.is_busy() && phase != Phase::Unavailable => {
            // A downloaded update stays the answer; nothing to look for.
            match phase {
                Phase::Ready(_) => (phase, None),
                _ => (Phase::Checking, Some(Effect::Check)),
            }
        }
        (Phase::Checking, E::CheckFinished(result)) => {
            let next = match result {
                Ok(Found::Nothing) => Phase::UpToDate,
                Ok(Found::EmptyFeed) => Phase::NoReleaseFound,
                Ok(Found::New(release)) => Phase::Available(release),
                Ok(Found::Downloaded(release)) => Phase::Ready(release),
                Err(problem) => Phase::Failed {
                    problem,
                    action: Action::Check,
                    release: None,
                },
            };
            (next, None)
        }

        (
            Phase::Available(release)
            | Phase::Failed {
                release: Some(release),
                action: Action::Download,
                ..
            },
            E::DownloadRequested(by),
        ) => match by {
            Some(by) => blocked(release, Action::Download, by),
            None => download(release),
        },
        (Phase::Downloading { release, percent }, E::Progress(now)) => (
            Phase::Downloading {
                release,
                // Never backwards: a failed delta falls back to the full
                // package and starts over.
                percent: percent.max(now.min(100)),
            },
            None,
        ),
        (Phase::Downloading { release, .. }, E::DownloadFinished(result)) => match result {
            Ok(()) => (Phase::Ready(release), None),
            Err(problem) => (
                Phase::Failed {
                    problem,
                    action: Action::Download,
                    release: Some(release),
                },
                None,
            ),
        },

        (
            Phase::Ready(release)
            | Phase::Failed {
                release: Some(release),
                action: Action::Restart,
                ..
            },
            E::RestartRequested(by),
        ) => match by {
            Some(by) => blocked(release, Action::Restart, by),
            None => (Phase::Restarting(release), Some(Effect::Restart)),
        },
        (Phase::Restarting(release), E::RestartInterrupted(by)) => {
            blocked(release, Action::Restart, by)
        }
        (Phase::Restarting(release), E::RestartFailed(problem)) => (
            Phase::Failed {
                problem,
                action: Action::Restart,
                release: Some(release),
            },
            None,
        ),

        (
            Phase::Blocked {
                release, action, ..
            },
            E::ActivityRead(by),
        ) => match (by, action) {
            (Some(by), _) => (
                Phase::Blocked {
                    release,
                    action,
                    by,
                },
                None,
            ),
            (None, Action::Restart) => (Phase::Ready(release), Some(Effect::AskAboutRestart)),
            (None, _) => download(release),
        },
        (
            Phase::Blocked {
                release, action, ..
            },
            E::Postponed,
        ) => match action {
            Action::Restart => (Phase::Ready(release), None),
            _ => (Phase::Available(release), None),
        },

        // A downloaded or running update is the user's own choice and stays.
        (
            Phase::Available(_)
            | Phase::UpToDate
            | Phase::NoReleaseFound
            | Phase::Failed {
                action: Action::Check | Action::Download,
                ..
            }
            | Phase::Blocked {
                action: Action::Download,
                ..
            },
            E::ChannelChanged,
        ) => (Phase::Idle, None),
        (phase, _) => (phase, None),
    }
}

fn blocked(release: Release, action: Action, by: Activity) -> (Phase, Option<Effect>) {
    (
        Phase::Blocked {
            release,
            action,
            by,
        },
        Some(Effect::WatchActivity),
    )
}

fn download(release: Release) -> (Phase, Option<Effect>) {
    (
        Phase::Downloading {
            release,
            percent: 0,
        },
        Some(Effect::Download),
    )
}

/// The problem behind an error from the updater's network layer. An HTTP
/// status means the server was reached; everything else is the connection.
pub fn network_problem(message: &str) -> Problem {
    if message.to_ascii_lowercase().contains("http status") {
        Problem::Server
    } else {
        Problem::Offline
    }
}

/// The problem behind a file error.
pub fn io_problem(error: &std::io::Error) -> Problem {
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::PermissionDenied => Problem::AccessDenied,
        ErrorKind::StorageFull => Problem::DiskFull,
        // The connection broke in the middle of the download.
        ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::ConnectionRefused
        | ErrorKind::NotConnected
        | ErrorKind::TimedOut
        | ErrorKind::UnexpectedEof => Problem::Offline,
        _ => Problem::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_ACTIVITIES: [Activity; 4] = [
        Activity::Recording,
        Activity::Dictation,
        Activity::Finishing,
        Activity::Import,
    ];

    fn release() -> Release {
        Release {
            version: "0.5.6".into(),
            size: Some(1_000),
            notes: String::new(),
        }
    }

    fn failed(action: Action) -> Phase {
        Phase::Failed {
            problem: Problem::Offline,
            action,
            release: (action != Action::Check).then(release),
        }
    }

    fn blocked_by(action: Action, by: Activity) -> Phase {
        Phase::Blocked {
            release: release(),
            action,
            by,
        }
    }

    /// Every phase, for the rules that hold in all of them.
    fn phases() -> Vec<Phase> {
        vec![
            Phase::Idle,
            Phase::Unavailable,
            Phase::Checking,
            Phase::UpToDate,
            Phase::NoReleaseFound,
            Phase::Available(release()),
            blocked_by(Action::Download, Activity::Recording),
            blocked_by(Action::Restart, Activity::Recording),
            Phase::Downloading {
                release: release(),
                percent: 40,
            },
            Phase::Ready(release()),
            Phase::Restarting(release()),
            failed(Action::Check),
            failed(Action::Download),
            failed(Action::Restart),
        ]
    }

    #[test]
    fn the_whole_way_from_check_to_restart() {
        let (phase, effect) = step(Phase::Idle, Event::CheckRequested);
        assert_eq!((&phase, effect), (&Phase::Checking, Some(Effect::Check)));
        let (phase, effect) = step(phase, Event::CheckFinished(Ok(Found::New(release()))));
        // Found is not downloaded: that is the user's click.
        assert_eq!((&phase, effect), (&Phase::Available(release()), None));
        let (phase, effect) = step(phase, Event::DownloadRequested(None));
        assert_eq!(effect, Some(Effect::Download));
        let (phase, _) = step(phase, Event::Progress(55));
        assert_eq!(
            phase,
            Phase::Downloading {
                release: release(),
                percent: 55
            }
        );
        let (phase, effect) = step(phase, Event::DownloadFinished(Ok(())));
        assert_eq!((&phase, effect), (&Phase::Ready(release()), None));
        let (phase, effect) = step(phase, Event::RestartRequested(None));
        assert_eq!(
            (phase, effect),
            (Phase::Restarting(release()), Some(Effect::Restart))
        );
    }

    /// #55: an update must never cut off a recording or a dictation.
    #[test]
    fn nothing_downloads_or_restarts_while_the_user_works() {
        for by in ALL_ACTIVITIES {
            for phase in phases() {
                for event in [
                    Event::DownloadRequested(Some(by)),
                    Event::RestartRequested(Some(by)),
                    Event::ActivityRead(Some(by)),
                    Event::RestartInterrupted(by),
                ] {
                    let (_, effect) = step(phase.clone(), event.clone());
                    assert!(
                        !matches!(effect, Some(Effect::Download | Effect::Restart)),
                        "{phase:?} + {event:?} gave {effect:?}"
                    );
                }
            }
            let (phase, effect) = step(Phase::Ready(release()), Event::RestartRequested(Some(by)));
            assert_eq!(phase, blocked_by(Action::Restart, by));
            assert_eq!(effect, Some(Effect::WatchActivity));
            let (phase, _) = step(
                Phase::Available(release()),
                Event::DownloadRequested(Some(by)),
            );
            assert_eq!(phase, blocked_by(Action::Download, by));
        }
    }

    #[test]
    fn only_an_explicit_request_restarts() {
        for phase in phases() {
            for event in [
                Event::CheckRequested,
                Event::CheckFinished(Ok(Found::Downloaded(release()))),
                Event::DownloadRequested(None),
                Event::DownloadFinished(Ok(())),
                Event::ActivityRead(None),
                Event::Postponed,
                Event::ChannelChanged,
            ] {
                let (_, effect) = step(phase.clone(), event.clone());
                assert_ne!(effect, Some(Effect::Restart), "{phase:?} + {event:?}");
            }
        }
    }

    #[test]
    fn a_blocked_restart_asks_again_and_a_blocked_download_starts() {
        let (phase, effect) = step(
            blocked_by(Action::Restart, Activity::Recording),
            Event::ActivityRead(None),
        );
        assert_eq!(
            (phase, effect),
            (Phase::Ready(release()), Some(Effect::AskAboutRestart))
        );
        let (phase, effect) = step(
            blocked_by(Action::Download, Activity::Recording),
            Event::ActivityRead(None),
        );
        assert!(matches!(phase, Phase::Downloading { percent: 0, .. }));
        assert_eq!(effect, Some(Effect::Download));
        // The recording has stopped, but its audio is still being saved.
        let (phase, _) = step(
            blocked_by(Action::Restart, Activity::Recording),
            Event::ActivityRead(Some(Activity::Finishing)),
        );
        assert_eq!(phase, blocked_by(Action::Restart, Activity::Finishing));
    }

    #[test]
    fn a_recording_that_starts_after_the_click_still_wins() {
        let (phase, effect) = step(
            Phase::Restarting(release()),
            Event::RestartInterrupted(Activity::Recording),
        );
        assert_eq!(phase, blocked_by(Action::Restart, Activity::Recording));
        assert_eq!(effect, Some(Effect::WatchActivity));
    }

    #[test]
    fn postponing_keeps_what_was_found_or_downloaded() {
        let postponed = |phase| step(phase, Event::Postponed).0;
        assert_eq!(
            postponed(blocked_by(Action::Restart, Activity::Recording)),
            Phase::Ready(release())
        );
        assert_eq!(
            postponed(blocked_by(Action::Download, Activity::Recording)),
            Phase::Available(release())
        );
        assert_eq!(postponed(Phase::Ready(release())), Phase::Ready(release()));
    }

    #[test]
    fn a_failure_can_be_retried_at_the_step_that_failed() {
        let (phase, effect) = step(failed(Action::Check), Event::CheckRequested);
        assert_eq!((phase, effect), (Phase::Checking, Some(Effect::Check)));
        let (_, effect) = step(failed(Action::Download), Event::DownloadRequested(None));
        assert_eq!(effect, Some(Effect::Download));
        let (_, effect) = step(failed(Action::Restart), Event::RestartRequested(None));
        assert_eq!(effect, Some(Effect::Restart));
        // A package that failed its check must be downloaded again first.
        let (phase, effect) = step(failed(Action::Download), Event::RestartRequested(None));
        assert_eq!((phase, effect), (failed(Action::Download), None));
    }

    #[test]
    fn double_clicks_and_late_answers_change_nothing() {
        for phase in phases().into_iter().filter(Phase::is_busy) {
            for event in [
                Event::CheckRequested,
                Event::DownloadRequested(None),
                Event::RestartRequested(None),
            ] {
                assert_eq!(step(phase.clone(), event), (phase.clone(), None));
            }
        }
        for phase in phases() {
            if phase != Phase::Checking {
                let late = Event::CheckFinished(Ok(Found::New(release())));
                assert_eq!(step(phase.clone(), late), (phase, None));
            }
        }
        assert_eq!(
            step(Phase::Unavailable, Event::CheckRequested),
            (Phase::Unavailable, None)
        );
    }

    #[test]
    fn progress_never_runs_backwards() {
        // The delta failed at 70 % and the full package starts over.
        let at = |percent| Phase::Downloading {
            release: release(),
            percent,
        };
        assert_eq!(step(at(70), Event::Progress(5)).0, at(70));
        assert_eq!(step(at(70), Event::Progress(200)).0, at(100));
    }

    #[test]
    fn another_channel_forgets_the_offer_but_not_a_download() {
        let change = |phase| step(phase, Event::ChannelChanged).0;
        assert_eq!(change(Phase::Available(release())), Phase::Idle);
        assert_eq!(change(Phase::UpToDate), Phase::Idle);
        assert_eq!(
            change(blocked_by(Action::Download, Activity::Recording)),
            Phase::Idle
        );
        assert_eq!(change(Phase::Ready(release())), Phase::Ready(release()));
        assert_eq!(change(failed(Action::Restart)), failed(Action::Restart));
    }

    #[test]
    fn a_recording_is_named_before_other_work() {
        let all = Running {
            recording: true,
            dictation: true,
            finishing: true,
            import: true,
        };
        assert_eq!(all.activity(), Some(Activity::Recording));
        let import = Running {
            import: true,
            ..Default::default()
        };
        assert_eq!(import.activity(), Some(Activity::Import));
        assert_eq!(Running::default().activity(), None);
    }

    #[test]
    fn errors_are_told_apart() {
        use std::io::{Error, ErrorKind};
        assert_eq!(
            network_problem("Network error: Http error: http status: 403"),
            Problem::Server
        );
        assert_eq!(
            network_problem("io: failed to lookup address information"),
            Problem::Offline
        );
        let io = |kind| io_problem(&Error::from(kind));
        assert_eq!(io(ErrorKind::PermissionDenied), Problem::AccessDenied);
        assert_eq!(io(ErrorKind::StorageFull), Problem::DiskFull);
        assert_eq!(io(ErrorKind::ConnectionReset), Problem::Offline);
        assert_eq!(io(ErrorKind::InvalidData), Problem::Other);
    }
}
