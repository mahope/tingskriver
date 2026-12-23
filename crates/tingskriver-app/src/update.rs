//! Installer hooks and updates through Velopack (`installer/README.md`).
//!
//! [`handle_installer_events`] runs first thing at startup: the installer
//! starts the app with a hook argument after install, after update and
//! before uninstall, and the app does its part (`tingskriver_core::install`)
//! and exits. [`apply_pending_update`] runs once this process is the only
//! instance and applies an update that was downloaded earlier, so an update
//! takes effect at the next start without ever replacing the files of an
//! instance that is still running (and perhaps recording).
//!
//! [`start`] sets up the updater the user sees (Om, Indstillinger, tray):
//! the phases and rules are `tingskriver_core::updates::flow`, the user's
//! choices `tingskriver_core::updates::settings`. This module only runs what
//! the state machine asks for: Velopack, threads, and reading what the app is
//! busy with. Nothing is downloaded before the user asks, and nothing at all
//! happens outside an installed copy: `cargo run` and portable copies never
//! update themselves.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use tingskriver_core::updates::flow::{step, Activity, Effect, Event, Phase, Problem, Running};
use tingskriver_core::updates::settings::{Channel, UpdateSettings};
use tokio::sync::{mpsc, watch};

/// Releases and the update feed (`releases.win.json` on each release).
pub const REPO_URL: &str = "https://github.com/mahope/tingskriver";

/// The release page of `version` (`.github/workflows/app-release.yml` tags).
pub fn release_url(version: &str) -> String {
    [REPO_URL, "/releases/tag/app-v", version].concat()
}

/// `TINGSKRIVER_UPDATE_FEED`: `off`, a folder with Velopack release files
/// or an `http(s)` URL to such a folder. For tests on a VM without a
/// GitHub release.
pub const FEED_ENV: &str = "TINGSKRIVER_UPDATE_FEED";

/// `TINGSKRIVER_UPDATE_DOWNLOAD=1`: the automatic check also downloads what
/// it finds. Only for `installer/smoke-test.ps1`, which has no user to press
/// "Hent og installér".
pub const DOWNLOAD_ENV: &str = "TINGSKRIVER_UPDATE_DOWNLOAD";

/// How often a blocked update looks at whether the work is done.
const ACTIVITY_INTERVAL: Duration = Duration::from_secs(1);

/// The longest sleep of the background thread before it looks at the clock
/// again (the computer may have slept for days).
const LONGEST_SLEEP: Duration = Duration::from_secs(60 * 60);

/// Where updates come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Feed {
    /// GitHub Releases of [`REPO_URL`]; pre-releases only in the beta
    /// channel.
    GitHub {
        prerelease: bool,
    },
    Folder(PathBuf),
    Http(String),
    Off,
}

impl Feed {
    /// The feed for this build, from [`FEED_ENV`] when set. Without a chosen
    /// channel a pre-release follows beta and a release follows stable.
    pub fn choose(env: Option<&str>, version: &str, channel: Option<Channel>) -> Feed {
        match env.map(str::trim).filter(|value| !value.is_empty()) {
            None => Feed::GitHub {
                prerelease: effective_channel(channel, version) == Channel::Beta,
            },
            Some(value) if value.eq_ignore_ascii_case("off") || value == "0" => Feed::Off,
            Some(value) if value.starts_with("http://") || value.starts_with("https://") => {
                Feed::Http(value.to_string())
            }
            Some(value) => Feed::Folder(PathBuf::from(value)),
        }
    }
}

/// `0.5.1-dev.1` is a pre-release, `0.5.1` is not (semver).
pub fn is_prerelease(version: &str) -> bool {
    version.split('+').next().unwrap_or(version).contains('-')
}

/// The channel in use: the user's choice, or the installed version's own.
pub fn effective_channel(chosen: Option<Channel>, version: &str) -> Channel {
    chosen.unwrap_or(if is_prerelease(version) {
        Channel::Beta
    } else {
        Channel::Stable
    })
}

/// Is `exe` inside a Velopack installation (`<root>\current\<exe>` next
/// to `<root>\Update.exe`)?
pub fn is_installed_layout(exe: &Path, exists: impl Fn(&Path) -> bool) -> bool {
    let Some(current) = exe.parent() else {
        return false;
    };
    let named_current = current
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("current"));
    named_current
        && current
            .parent()
            .is_some_and(|root| exists(&root.join("Update.exe")))
}

fn installed_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    is_installed_layout(&exe, Path::exists).then_some(exe)
}

/// Is this start a Velopack hook (`--veloapp-install 0.5.1` and so on)?
pub fn is_hook_invocation(args: &[String]) -> bool {
    args.first()
        .is_some_and(|arg| arg.to_ascii_lowercase().starts_with("--veloapp-"))
}

/// Set when Velopack restarted the app right after applying an update.
static RESTARTED_AFTER_UPDATE: AtomicBool = AtomicBool::new(false);

/// Run the installer's hooks. Call first in `main`, after logging: a hook
/// argument makes the process exit here. A downloaded update is not applied
/// here (a second launch must not stop the running instance), but by
/// [`apply_pending_update`].
pub fn handle_installer_events() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let installed = installed_exe();
    // A hook must never fall through to a normal start with a window, even
    // if the layout check is wrong; Velopack itself handles a hook outside
    // an installation by logging and returning.
    if installed.is_none() && !is_hook_invocation(&args) {
        return;
    }
    let exe = installed
        .or_else(|| std::env::current_exe().ok())
        .unwrap_or_default();
    platform::run_velopack_app(exe);
    if is_hook_invocation(&args) {
        log::warn!("installer: hook {args:?} was not handled; exiting");
        std::process::exit(0);
    }
}

/// Should this start apply a downloaded update? Only an installed copy that
/// is the sole instance, and not right after Velopack restarted it, so a
/// failed apply cannot loop.
pub fn should_apply_pending(installed: bool, primary: bool, restarted: bool) -> bool {
    installed && primary && !restarted
}

/// Apply an update downloaded by an earlier run: Velopack's updater waits
/// for this process to exit, installs the package and starts the app again
/// with the same arguments (a `--hidden` start stays hidden). Call only
/// once this process holds the single-instance claim (`primary`), before
/// anything is recorded; returns when there is nothing to apply.
pub fn apply_pending_update(primary: bool) {
    let installed = installed_exe().is_some();
    let restarted = RESTARTED_AFTER_UPDATE.load(Ordering::Relaxed);
    if !should_apply_pending(installed, primary, restarted) {
        if installed && !primary {
            log::info!("update: not the only instance; a downloaded update waits");
        }
        return;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    platform::apply_pending(&args);
}

/// What the app shows the user without being asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// The automatic check found a new version.
    Available(String),
    /// The download is done.
    Ready(String),
    /// The work that held back "Genstart nu" is done.
    AskRestart(String),
    /// Velopack's updater waits for this process: quit now.
    Quit,
}

/// The one updater of this process.
struct Updater {
    phase: watch::Sender<Phase>,
    notices: mpsc::UnboundedSender<Notice>,
    data_dir: PathBuf,
    recorder: Arc<tingskriver_host::Recorder>,
    runtime: tokio::runtime::Handle,
    /// The last check that got an answer, also when it could not be saved.
    last_check: Mutex<Option<chrono::DateTime<chrono::Utc>>>,
    /// The background thread sleeps on this; saving the settings wakes it.
    woken: Mutex<bool>,
    wake: Condvar,
}

static UPDATER: OnceLock<Arc<Updater>> = OnceLock::new();

/// What the window listens to.
pub struct Listener {
    pub phase: watch::Receiver<Phase>,
    pub notices: mpsc::UnboundedReceiver<Notice>,
}

/// Set up the updater and start the automatic checks. Call once, when the
/// recorder exists: an update must be able to see a running recording.
pub fn start(
    data_dir: PathBuf,
    recorder: Arc<tingskriver_host::Recorder>,
    runtime: tokio::runtime::Handle,
) -> Listener {
    let env = std::env::var(FEED_ENV).ok();
    let off = Feed::choose(env.as_deref(), crate::about::VERSION, None) == Feed::Off;
    let phase = if installed_exe().is_none() {
        log::info!("update: not an installed copy; updates are off");
        Phase::Unavailable
    } else if off {
        log::info!("update: turned off by {FEED_ENV}");
        Phase::Unavailable
    } else {
        Phase::Idle
    };
    let active = phase != Phase::Unavailable;
    let (phase, phase_receiver) = watch::channel(phase);
    let (notices, notice_receiver) = mpsc::unbounded_channel();
    let updater = Arc::new(Updater {
        phase,
        notices,
        data_dir,
        recorder,
        runtime,
        last_check: Mutex::new(None),
        woken: Mutex::new(false),
        wake: Condvar::new(),
    });
    if active {
        let background = updater.clone();
        let spawned = std::thread::Builder::new()
            .name("tingskriver-update".to_string())
            .spawn(move || background.check_forever());
        if let Err(e) = spawned {
            log::warn!("update: could not start the update thread: {e}");
        }
    }
    let _ = UPDATER.set(updater);
    Listener {
        phase: phase_receiver,
        notices: notice_receiver,
    }
}

/// "Søg efter opdateringer". The user's own request, so it also works with
/// automatic checks turned off.
pub fn request_check() {
    request(|_| Event::CheckRequested);
}

/// "Hent og installér".
pub fn request_download() {
    request(|updater| Event::DownloadRequested(updater.activity()));
}

/// "Genstart nu".
pub fn request_restart() {
    request(|updater| Event::RestartRequested(updater.activity()));
}

/// "Genstart senere", or giving up a waiting download.
pub fn postpone() {
    request(|_| Event::Postponed);
}

fn request(event: impl FnOnce(&Updater) -> Event) {
    if let Some(updater) = UPDATER.get() {
        let event = event(updater);
        updater.dispatch(event);
    }
}

/// Save a change of the user's choices. Blocks on the disk, so call it off
/// the UI thread. A new channel forgets what the old one offered and is
/// checked soon.
pub fn change_settings(
    data_dir: &Path,
    change: impl FnOnce(&mut UpdateSettings),
) -> Result<UpdateSettings, String> {
    let mut channel_changed = false;
    let saved = UpdateSettings::change(data_dir, |settings| {
        let before = effective_channel(settings.channel, crate::about::VERSION);
        change(settings);
        channel_changed = effective_channel(settings.channel, crate::about::VERSION) != before;
        if channel_changed {
            settings.last_check = None;
        }
    })?;
    if let Some(updater) = UPDATER.get() {
        if channel_changed {
            updater.remember_check(None);
            updater.dispatch(Event::ChannelChanged);
        }
        *updater.woken.lock().unwrap_or_else(|e| e.into_inner()) = true;
        updater.wake.notify_all();
    }
    Ok(saved)
}

/// The log line for a phase; `installer/smoke-test.ps1` waits for these exact
/// words, also from the version before this one.
fn log_line(phase: &Phase) -> Option<String> {
    Some(match phase {
        Phase::Ready(release) => {
            format!(
                "update: ReadyAtRestart {{ version: {:?} }}",
                release.version
            )
        }
        Phase::UpToDate => "update: UpToDate".to_string(),
        Phase::NoReleaseFound => "update: NoReleaseFound".to_string(),
        Phase::Available(release) => {
            format!("update: Available {{ version: {:?} }}", release.version)
        }
        Phase::Failed {
            problem, action, ..
        } => format!("update: Failed {{ action: {action:?}, problem: {problem:?} }}"),
        Phase::Blocked { action, by, .. } => {
            format!("update: Blocked {{ action: {action:?}, by: {by:?} }}")
        }
        _ => return None,
    })
}

/// Stop new recordings and make sure nothing else runs, right before the app
/// closes. On `Err` recordings are allowed again. `activity` is read once
/// more after blocking, so work that started in between is seen.
async fn hold_for_restart(
    activity: impl Fn() -> Option<Activity>,
    block: impl std::future::Future<Output = bool>,
    unblock: impl FnOnce(),
) -> Result<(), Activity> {
    if let Some(by) = activity() {
        return Err(by);
    }
    if !block.await {
        return Err(Activity::Recording);
    }
    if let Some(by) = activity() {
        unblock();
        return Err(by);
    }
    Ok(())
}

impl Updater {
    /// Take `event` through the state machine and publish the new phase.
    fn advance(&self, event: Event) -> Option<Effect> {
        let mut effect = None;
        self.phase.send_if_modified(|phase| {
            let before = phase.clone();
            let (next, todo) = step(before.clone(), event);
            effect = todo;
            if next == before {
                return false;
            }
            if std::mem::discriminant(&next) != std::mem::discriminant(&before) {
                if let Some(line) = log_line(&next) {
                    log::info!("{line}");
                }
            }
            *phase = next;
            true
        });
        effect
    }

    /// Take `event` and run what it asks for on another thread.
    fn dispatch(self: &Arc<Self>, event: Event) {
        let Some(effect) = self.advance(event) else {
            return;
        };
        let this = self.clone();
        match effect {
            Effect::Check => {
                self.runtime.spawn_blocking(move || this.check());
            }
            Effect::Download => {
                self.runtime.spawn_blocking(move || this.download());
            }
            Effect::Restart => {
                self.runtime.spawn(async move { this.restart().await });
            }
            Effect::WatchActivity => {
                self.runtime.spawn(async move {
                    while matches!(*this.phase.borrow(), Phase::Blocked { .. }) {
                        tokio::time::sleep(ACTIVITY_INTERVAL).await;
                        this.dispatch(Event::ActivityRead(this.activity()));
                    }
                });
            }
            Effect::AskAboutRestart => self.notify(Notice::AskRestart),
        }
    }

    /// Send the notice for the release of the current phase.
    fn notify(&self, notice: fn(String) -> Notice) {
        let version = self.phase.borrow().release().map(|r| r.version.clone());
        if let Some(version) = version {
            let _ = self.notices.send(notice(version));
        }
    }

    /// What an update must not interrupt right now.
    fn activity(&self) -> Option<Activity> {
        use tingskriver_core::{audio, dictation};
        use tingskriver_host::recorder::Phase as RecorderPhase;
        let recorder = self.recorder.state().phase;
        Running {
            recording: audio::recording_commands::is_recording_now()
                || recorder.is_recording()
                || matches!(recorder, RecorderPhase::Starting | RecorderPhase::Stopping),
            dictation: dictation::service::is_busy(),
            finishing: matches!(
                recorder,
                RecorderPhase::SavingMeeting | RecorderPhase::Finishing
            ) || audio::finalize::is_finalizing()
                || audio::retranscription::is_retranscription_in_progress(),
            import: audio::import::is_import_in_progress(),
        }
        .activity()
    }

    fn settings(&self) -> UpdateSettings {
        UpdateSettings::load(&self.data_dir).unwrap_or_else(|e| {
            log::warn!("update: settings not readable, no automatic checks: {e}");
            UpdateSettings::unreadable()
        })
    }

    fn remember_check(&self, at: Option<chrono::DateTime<chrono::Utc>>) {
        *self.last_check.lock().unwrap_or_else(|e| e.into_inner()) = at;
    }

    fn feed(&self) -> Feed {
        let env = std::env::var(FEED_ENV).ok();
        Feed::choose(
            env.as_deref(),
            crate::about::VERSION,
            self.settings().channel,
        )
    }

    fn check(self: &Arc<Self>) {
        let mut feed = self.feed();
        let result = loop {
            let result = platform::check(&feed);
            let now = self.feed();
            if now == feed {
                break result;
            }
            // The user chose another channel meanwhile: ask that one instead.
            feed = now;
        };
        if result.is_ok() {
            let now = chrono::Utc::now();
            self.remember_check(Some(now));
            if let Err(e) = UpdateSettings::note_check(&self.data_dir, now) {
                log::warn!("update: could not note the check: {e}");
            }
        }
        self.dispatch(Event::CheckFinished(result));
    }

    fn download(self: &Arc<Self>) {
        let (progress, received) = std::sync::mpsc::channel::<i16>();
        let reporter = self.clone();
        let forwarding = std::thread::spawn(move || {
            for percent in received {
                reporter.dispatch(Event::Progress(percent.clamp(0, 100) as u8));
            }
        });
        let result = platform::download(&self.feed(), progress);
        // The sender is gone; the last progress lands before the result.
        let _ = forwarding.join();
        self.dispatch(Event::DownloadFinished(result));
        if matches!(*self.phase.borrow(), Phase::Ready(_)) {
            self.notify(Notice::Ready);
        }
    }

    async fn restart(self: &Arc<Self>) {
        use tingskriver_core::audio::recording_commands::{
            block_recordings_if_idle, unblock_recordings,
        };
        let held = hold_for_restart(
            || self.activity(),
            block_recordings_if_idle(),
            unblock_recordings,
        )
        .await;
        if let Err(by) = held {
            self.dispatch(Event::RestartInterrupted(by));
            return;
        }
        let started = tokio::task::spawn_blocking(platform::restart)
            .await
            .unwrap_or(Err(Problem::Other));
        match started {
            Ok(()) => {
                let _ = self.notices.send(Notice::Quit);
            }
            Err(problem) => {
                unblock_recordings();
                self.dispatch(Event::RestartFailed(problem));
            }
        }
    }

    /// The automatic checks, by the user's choice.
    fn check_forever(self: Arc<Self>) {
        let download = std::env::var(DOWNLOAD_ENV).is_ok_and(|value| value == "1");
        let (mut first, mut failed) = (true, false);
        loop {
            let remembered = *self.last_check.lock().unwrap_or_else(|e| e.into_inner());
            let due = self.settings().with_last_check(remembered).next_check(
                chrono::Utc::now(),
                first,
                failed,
            );
            let long = due.is_none_or(|wait| wait > LONGEST_SLEEP);
            if self.sleep(due.unwrap_or(LONGEST_SLEEP).min(LONGEST_SLEEP)) {
                // New choices: do not hold them back for an earlier failure.
                failed = false;
                continue;
            }
            if long {
                continue;
            }
            // Read again right before the network: the user may have turned
            // the checks off while the thread slept.
            if !self.settings().automatic {
                continue;
            }
            first = false;
            // An update the user already knows about stays what is offered.
            let known = self.phase.borrow().release().is_some();
            if known || self.advance(Event::CheckRequested) != Some(Effect::Check) {
                failed = false;
                // Look again later, not at once.
                self.sleep(LONGEST_SLEEP);
                continue;
            }
            self.check();
            let phase = self.phase.borrow().clone();
            failed = matches!(phase, Phase::Failed { .. });
            if matches!(phase, Phase::Available(_)) {
                self.notify(Notice::Available);
                if download {
                    self.dispatch(Event::DownloadRequested(self.activity()));
                }
            }
        }
    }

    /// Sleep for `wait`; `true` when the settings changed meanwhile.
    fn sleep(&self, wait: Duration) -> bool {
        let woken = self.woken.lock().unwrap_or_else(|e| e.into_inner());
        let (mut woken, _) = self
            .wake
            .wait_timeout_while(woken, wait, |woken| !*woken)
            .unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *woken)
    }
}

#[cfg(windows)]
mod platform {
    use std::path::PathBuf;

    use std::sync::atomic::Ordering;
    use std::sync::Mutex;

    use tingskriver_core::updates::flow::{io_problem, network_problem, Found, Problem, Release};
    use velopack::sources::{FileSource, GithubSource, HttpSource, NoneSource};
    use velopack::{UpdateCheck, UpdateInfo, UpdateManager, VelopackApp, VelopackAsset};

    use super::{Feed, REPO_URL, RESTARTED_AFTER_UPDATE};

    fn log_report(hook: &str, report: Vec<String>) {
        for line in report {
            log::info!("installer {hook}: {line}");
        }
    }

    pub fn run_velopack_app(exe: PathBuf) {
        let (install_exe, update_exe) = (exe.clone(), exe);
        VelopackApp::build()
            // Applied by `apply_pending` once this is the only instance.
            .set_auto_apply_on_startup(false)
            .on_after_install_fast_callback(move |version| {
                log::info!("installer: installed {version}");
                log_report(
                    "install",
                    tingskriver_core::install::after_install(&install_exe),
                );
            })
            .on_after_update_fast_callback(move |version| {
                log::info!("installer: updated to {version}");
                log_report(
                    "update",
                    tingskriver_core::install::after_update(&update_exe),
                );
            })
            .on_before_uninstall_fast_callback(|version| {
                log::info!("installer: uninstalling {version}");
                log_report("uninstall", tingskriver_core::install::before_uninstall());
            })
            .on_restarted(|version| {
                RESTARTED_AFTER_UPDATE.store(true, Ordering::Relaxed);
                log::info!("installer: restarted after updating to {version}");
            })
            .run();
    }

    pub fn apply_pending(args: &[String]) {
        let manager = match UpdateManager::new(NoneSource {}, None, None) {
            Ok(manager) => manager,
            Err(e) => {
                log::warn!("update: could not look for a downloaded update: {e}");
                return;
            }
        };
        let Some(pending) = manager.get_update_pending_restart() else {
            return;
        };
        log::info!("update: applying {} and restarting", pending.Version);
        // Exits the process when the updater starts.
        if let Err(e) = manager.apply_updates_and_restart_with_args(&pending, args) {
            log::warn!("update: could not apply {}: {e}", pending.Version);
        }
    }

    fn manager(feed: &Feed) -> Result<UpdateManager, velopack::Error> {
        match feed {
            Feed::GitHub { prerelease } => {
                UpdateManager::new(GithubSource::new(REPO_URL, None, *prerelease), None, None)
            }
            Feed::Folder(dir) => UpdateManager::new(FileSource::new(dir), None, None),
            Feed::Http(url) => UpdateManager::new(HttpSource::new(url), None, None),
            Feed::Off => Err(velopack::Error::Other("updates are off".to_string())),
        }
    }

    /// What the last check found, for the download.
    static FOUND: Mutex<Option<UpdateInfo>> = Mutex::new(None);

    fn problem(doing: &str, error: velopack::Error) -> Problem {
        use velopack::Error;
        log::warn!("update: {doing}: {error}");
        match error {
            Error::Io(e) => io_problem(&e),
            Error::Network(e) => network_problem(&e.to_string()),
            Error::ChecksumInvalid(..)
            | Error::SizeInvalid(..)
            | Error::InvalidPackage(..)
            | Error::Zip(..) => Problem::Untrusted,
            _ => Problem::Other,
        }
    }

    fn release(asset: &VelopackAsset, size: u64) -> Release {
        Release {
            version: asset.Version.clone(),
            size: (size > 0).then_some(size),
            notes: asset.NotesMarkdown.clone(),
        }
    }

    pub fn check(feed: &Feed) -> Result<Found, Problem> {
        let manager = manager(feed).map_err(|e| problem("open the feed", e))?;
        if let Some(pending) = manager.get_update_pending_restart() {
            return Ok(Found::Downloaded(release(&pending, pending.Size)));
        }
        match manager.check_for_updates() {
            Ok(UpdateCheck::UpdateAvailable(update)) => {
                let full = &update.TargetFullRelease;
                let deltas: u64 = update.DeltasToTarget.iter().map(|delta| delta.Size).sum();
                let found = release(full, if deltas > 0 { deltas } else { full.Size });
                *FOUND.lock().unwrap_or_else(|e| e.into_inner()) = Some(*update);
                Ok(Found::New(found))
            }
            Ok(UpdateCheck::NoUpdateAvailable) => Ok(Found::Nothing),
            Ok(UpdateCheck::RemoteIsEmpty) => {
                log::warn!("update: the feed has no release of this app; newer releases of other kinds may hide it");
                Ok(Found::EmptyFeed)
            }
            Err(e) => Err(problem("check", e)),
        }
    }

    /// Download what [`check`] found. Velopack verifies size and checksum
    /// before the package counts as downloaded.
    pub fn download(feed: &Feed, progress: std::sync::mpsc::Sender<i16>) -> Result<(), Problem> {
        let manager = manager(feed).map_err(|e| problem("open the feed", e))?;
        // Taken: after a failure "Prøv igen" asks the feed again, since the
        // release may have been replaced.
        let found = FOUND.lock().unwrap_or_else(|e| e.into_inner()).take();
        let update = match found {
            Some(update) => update,
            None => match manager.check_for_updates() {
                Ok(UpdateCheck::UpdateAvailable(update)) => *update,
                Ok(_) => {
                    log::warn!("update: the version is no longer in the feed");
                    return Err(Problem::Other);
                }
                Err(e) => return Err(problem("check before the download", e)),
            },
        };
        log::info!(
            "update: downloading {} ({} delta packages)",
            update.TargetFullRelease.Version,
            update.DeltasToTarget.len()
        );
        manager
            .download_updates(&update, Some(progress))
            .map_err(|e| problem("download", e))
    }

    /// Start Velopack's updater for the downloaded version. It waits for this
    /// process to exit, installs and starts the app again.
    pub fn restart() -> Result<(), Problem> {
        let manager = UpdateManager::new(NoneSource {}, None, None)
            .map_err(|e| problem("open the downloaded update", e))?;
        let Some(pending) = manager.get_update_pending_restart() else {
            log::warn!("update: the downloaded version is gone");
            return Err(Problem::Other);
        };
        log::info!("update: restarting to install {}", pending.Version);
        manager
            .wait_exit_then_apply_updates(&pending, false, true, Vec::<String>::new())
            .map_err(|e| problem("start the installer", e))
    }
}

#[cfg(not(windows))]
mod platform {
    //! Only Windows has an installer; elsewhere the phase stays
    //! [`super::Phase::Unavailable`] and none of these are reached.
    use tingskriver_core::updates::flow::{Found, Problem};

    use super::Feed;

    pub fn run_velopack_app(_exe: std::path::PathBuf) {}

    pub fn apply_pending(_args: &[String]) {}

    pub fn check(_feed: &Feed) -> Result<Found, Problem> {
        Err(Problem::Other)
    }

    pub fn download(_feed: &Feed, _progress: std::sync::mpsc::Sender<i16>) -> Result<(), Problem> {
        Err(Problem::Other)
    }

    pub fn restart() -> Result<(), Problem> {
        Err(Problem::Other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_builds_follow_pre_releases_and_releases_do_not() {
        assert_eq!(
            Feed::choose(None, "0.5.1-dev.1", None),
            Feed::GitHub { prerelease: true }
        );
        assert_eq!(
            Feed::choose(None, "0.5.1", None),
            Feed::GitHub { prerelease: false }
        );
        assert_eq!(
            Feed::choose(Some("  "), "0.5.1", None),
            Feed::GitHub { prerelease: false }
        );
        assert!(!is_prerelease("0.5.1+build-7"));
        // The user's choice wins over the installed version.
        assert_eq!(
            Feed::choose(None, "0.5.1", Some(Channel::Beta)),
            Feed::GitHub { prerelease: true }
        );
        assert_eq!(
            Feed::choose(None, "0.5.1-dev.1", Some(Channel::Stable)),
            Feed::GitHub { prerelease: false }
        );
    }

    #[test]
    fn the_feed_can_be_overridden_for_tests() {
        assert_eq!(Feed::choose(Some("off"), "0.5.1", None), Feed::Off);
        assert_eq!(Feed::choose(Some("0"), "0.5.1", None), Feed::Off);
        assert_eq!(
            Feed::choose(Some(r"C:\feed"), "0.5.1", None),
            Feed::Folder(PathBuf::from(r"C:\feed"))
        );
        assert_eq!(
            Feed::choose(Some("http://10.0.0.5:8000/"), "0.5.1", None),
            Feed::Http("http://10.0.0.5:8000/".to_string())
        );
    }

    #[test]
    fn only_the_velopack_layout_counts_as_installed() {
        let root = PathBuf::from("root");
        let update_exe = root.join("Update.exe");
        let installed = root.join("current").join("tingskriver-app.exe");
        assert!(is_installed_layout(&installed, |p| p == update_exe));
        assert!(!is_installed_layout(&installed, |_| false));
        let dev = PathBuf::from("target")
            .join("release")
            .join("tingskriver-app.exe");
        assert!(!is_installed_layout(&dev, |_| true));
        assert!(!is_installed_layout(
            Path::new("tingskriver-app.exe"),
            |_| true
        ));
    }

    #[test]
    fn hook_arguments_are_recognised() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(is_hook_invocation(&args(&["--veloapp-install", "0.5.1"])));
        assert!(is_hook_invocation(&args(&["--VELOAPP-UNINSTALL", "0.5.1"])));
        assert!(!is_hook_invocation(&args(&["--hidden"])));
        assert!(!is_hook_invocation(&[]));
    }

    #[test]
    fn only_the_sole_installed_instance_applies_an_update() {
        assert!(should_apply_pending(true, true, false));
        // A second launch (Start menu while recording) leaves it alone.
        assert!(!should_apply_pending(true, false, false));
        assert!(!should_apply_pending(false, true, false));
        assert!(!should_apply_pending(true, true, true));
    }

    /// `installer/smoke-test.ps1` and older predecessors depend on it.
    #[test]
    fn the_smoke_test_finds_its_log_lines() {
        use tingskriver_core::updates::flow::{Action, Release};
        let ready = Phase::Ready(Release {
            version: "0.5.2".into(),
            ..Default::default()
        });
        assert_eq!(
            log_line(&ready).as_deref(),
            Some("update: ReadyAtRestart { version: \"0.5.2\" }")
        );
        let script = include_str!("../../../installer/smoke-test.ps1");
        assert!(script.contains("'update: ReadyAtRestart { version: \"'"));
        assert!(script.contains(DOWNLOAD_ENV));
        for (phase, line) in [
            (Phase::UpToDate, "update: UpToDate"),
            (Phase::NoReleaseFound, "update: NoReleaseFound"),
            (
                Phase::Failed {
                    problem: Problem::Offline,
                    action: Action::Check,
                    release: None,
                },
                "update: Failed",
            ),
        ] {
            assert!(log_line(&phase).unwrap().starts_with(line));
            assert!(script.contains(line));
        }
    }

    /// Drive [`hold_for_restart`] with what the app is busy with before and
    /// after recordings are blocked. Returns the result and whether
    /// recordings are still blocked.
    fn hold(
        before: Option<Activity>,
        idle: bool,
        after: Option<Activity>,
    ) -> (Result<(), Activity>, bool) {
        use std::cell::Cell;
        let blocked = Cell::new(false);
        let result = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(hold_for_restart(
                || if blocked.get() { after } else { before },
                async {
                    blocked.set(idle);
                    idle
                },
                || blocked.set(false),
            ));
        (result, blocked.get())
    }

    #[test]
    fn a_restart_never_interrupts_work() {
        assert_eq!(hold(None, true, None), (Ok(()), true));
        for by in [
            Activity::Recording,
            Activity::Dictation,
            Activity::Finishing,
            Activity::Import,
        ] {
            assert_eq!(hold(Some(by), true, None), (Err(by), false));
            // Started while recordings were being blocked: allowed again.
            assert_eq!(hold(None, true, Some(by)), (Err(by), false));
        }
        // Core says a recording is starting or running.
        assert_eq!(hold(None, false, None), (Err(Activity::Recording), false));
    }
}
