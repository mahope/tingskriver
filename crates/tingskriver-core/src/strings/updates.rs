//! Update texts (issue #170): the About dialog, the update dialog, the
//! settings section and the tray. The dialog follows Tauri's
//! `UpdateDialog.tsx`; what Tauri does not have (waiting for a recording,
//! "Genstart nu") is written for this app.

use crate::updates::flow::{Action, Activity, Phase, Problem};
use crate::updates::settings::{Channel, Frequency};

catalogue! {
    CHECK = "Søg efter opdateringer";
    CHECKING = "Søger efter opdateringer…";
    IDLE = "Der er ikke søgt efter opdateringer endnu.";
    UNAVAILABLE = "Opdateringer er ikke aktiveret i denne build";
    LATEST = "Du har den nyeste version";
    NO_RELEASE = "Fandt ingen udgivelser at opdatere fra. Prøv igen senere, eller vælg en anden kanal under Indstillinger.";
    AVAILABLE_TITLE = "Ny version";
    AVAILABLE_LINE = "Version {value} kan hentes";
    BLOCKED_TITLE = "Opdateringen venter";
    DOWNLOADING_TITLE = "Henter opdatering";
    DOWNLOADING_LINE = "Henter version {value}…";
    DOWNLOADING_HELP = "Du kan lukke vinduet imens. Tingskriver siger til, når opdateringen er klar.";
    DOWNLOADED_PERCENT = "{value} % hentet";
    READY_TITLE = "Opdatering klar";
    READY_LINE = "Version {value} er hentet";
    READY_HELP = "Genstart Tingskriver for at installere opdateringen. Venter du, installeres den, næste gang Tingskriver starter.";
    RESTARTING_TITLE = "Genstarter";
    RESTARTING_LINE = "Tingskriver lukker, installerer version {value} og starter igen…";
    FAILED_TITLE = "Opdatering mislykkedes";
    FAILED_CHECK = "Kunne ikke søge efter opdateringer";
    FAILED_DOWNLOAD = "Opdateringen kunne ikke hentes";
    FAILED_RESTART = "Opdateringen kunne ikke installeres";
    FAILED_UNCHANGED = "Tingskriver virker som før, og dine data er ikke ændret.";
    PROBLEM_OFFLINE = "Der er ingen forbindelse til GitHub. Tjek din internetforbindelse, og prøv igen.";
    PROBLEM_SERVER = "GitHub svarede med en fejl. Prøv igen om en times tid.";
    PROBLEM_UNTRUSTED = "Den hentede fil er beskadiget eller ikke ægte (forkert kontrolsum), så den er ikke installeret. Prøv at hente den igen.";
    PROBLEM_ACCESS = "Windows gav ikke adgang til Tingskrivers programmappe. Tjek, om et antivirusprogram blokerer, og prøv igen.";
    PROBLEM_DISK = "Der er ikke plads på disken. Frigør plads, og prøv igen.";
    PROBLEM_OTHER = "Der opstod en uventet fejl. Detaljerne står i logfilen.";
    BUSY_RECORDING = "Tingskriver optager.";
    BUSY_DICTATION = "Du dikterer.";
    BUSY_FINISHING = "Den seneste optagelse gøres færdig.";
    BUSY_IMPORT = "En import er i gang.";
    WAIT_DOWNLOAD = "Opdateringen hentes, når det er færdigt.";
    WAIT_RESTART = "Appen genstarter ikke imens. Du bliver spurgt igen, når det er færdigt.";
    ASK_RESTART = "Du kan genstarte nu og installere version {value}.";
    CURRENT = "Nuværende version:";
    NEW = "Ny version:";
    SIZE = "Størrelse:";
    NOTES = "Ændringer";
    NOTES_MISSING = "Ændringsloggen følger ikke med denne version.";
    NOTES_ONLINE = "Se udgivelsen på GitHub";
    NOTES_BULLET = "•";
    INSTALL = "Hent og installér";
    LATER = "Senere";
    RESTART_NOW = "Genstart nu";
    RESTART_LATER = "Genstart senere";
    CANCEL_WAIT = "Hent senere";
    RETRY = "Prøv igen";
    CLOSE = "Luk";
    SHOW = "Se opdateringen";
    SETTINGS_TITLE = "Opdateringer";
    SETTINGS_HELP = "Tingskriver henter nye versioner fra GitHub. Der sendes ingen oplysninger om dig eller dine møder.";
    SETTINGS_AUTOMATIC = "Søg automatisk efter opdateringer";
    SETTINGS_AUTOMATIC_HINT = "Du får besked om en ny version. Den hentes først, når du siger ja. Slået fra søger Tingskriver kun, når du selv trykker på knappen.";
    SETTINGS_FREQUENCY = "Hvor ofte";
    FREQUENCY_STARTUP = "Ved hver start";
    FREQUENCY_DAILY = "Dagligt";
    FREQUENCY_WEEKLY = "Ugentligt";
    SETTINGS_FREQUENCY_HELP = "Ved hver start betyder også hver sjette time, mens Tingskriver kører.";
    SETTINGS_CHANNEL = "Kanal";
    CHANNEL_STABLE = "Stabil";
    CHANNEL_BETA = "Beta";
    SETTINGS_CHANNEL_HELP = "Beta får nye funktioner først, men er mindre afprøvet. Skifter du til stabil, beholder du din version, til der kommer en nyere stabil.";
    SETTINGS_LOAD_FAILED = "Dit valg om opdateringer kunne ikke læses, så Tingskriver søger ikke automatisk. Vælg igen for at gemme det på ny.";
    SETTINGS_SAVE_FAILED = "Dit valg om opdateringer kunne ikke gemmes. Prøv igen.";
    SETTINGS_BADGE = "Indstillinger, en opdatering venter";
    TRAY_AVAILABLE = "Ny version {value}…";
    TRAY_READY = "Genstart og opdatér til {value}…";
}

fn fill(template: &str, value: &str) -> String {
    template.replace("{value}", value)
}

/// One line about where the updater is, for About, Indstillinger and
/// screen readers.
pub fn status(phase: &Phase) -> String {
    match phase {
        Phase::Idle => IDLE.to_string(),
        Phase::Unavailable => UNAVAILABLE.to_string(),
        Phase::Checking => CHECKING.to_string(),
        Phase::UpToDate => LATEST.to_string(),
        Phase::NoReleaseFound => NO_RELEASE.to_string(),
        Phase::Available(release) => fill(AVAILABLE_LINE, &release.version),
        Phase::Blocked { action, by, .. } => blocked(*action, *by),
        Phase::Downloading { release, .. } => fill(DOWNLOADING_LINE, &release.version),
        Phase::Ready(release) => fill(READY_LINE, &release.version),
        Phase::Restarting(release) => fill(RESTARTING_LINE, &release.version),
        Phase::Failed {
            problem, action, ..
        } => format!("{}. {}", failed(*action), problem_text(*problem)),
    }
}

pub fn failed(action: Action) -> &'static str {
    match action {
        Action::Check => FAILED_CHECK,
        Action::Download => FAILED_DOWNLOAD,
        Action::Restart => FAILED_RESTART,
    }
}

/// What happened and what the user can do about it.
pub fn problem_text(problem: Problem) -> &'static str {
    match problem {
        Problem::Offline => PROBLEM_OFFLINE,
        Problem::Server => PROBLEM_SERVER,
        Problem::Untrusted => PROBLEM_UNTRUSTED,
        Problem::AccessDenied => PROBLEM_ACCESS,
        Problem::DiskFull => PROBLEM_DISK,
        Problem::Other => PROBLEM_OTHER,
    }
}

/// Why the update waits, and what happens afterwards.
pub fn blocked(action: Action, by: Activity) -> String {
    let busy = match by {
        Activity::Recording => BUSY_RECORDING,
        Activity::Dictation => BUSY_DICTATION,
        Activity::Finishing => BUSY_FINISHING,
        Activity::Import => BUSY_IMPORT,
    };
    let wait = match action {
        Action::Restart => WAIT_RESTART,
        _ => WAIT_DOWNLOAD,
    };
    format!("{busy} {wait}")
}

pub fn available_line(version: &str) -> String {
    fill(AVAILABLE_LINE, version)
}

pub fn ready_line(version: &str) -> String {
    fill(READY_LINE, version)
}

pub fn ask_restart(version: &str) -> String {
    fill(ASK_RESTART, version)
}

/// A label and its value as one phrase, for screen readers.
pub fn fact(label: &str, value: &str) -> String {
    format!("{label} {value}")
}

pub fn downloaded_percent(percent: u8) -> String {
    fill(DOWNLOADED_PERCENT, &percent.to_string())
}

pub fn frequency(frequency: Frequency) -> &'static str {
    match frequency {
        Frequency::Startup => FREQUENCY_STARTUP,
        Frequency::Daily => FREQUENCY_DAILY,
        Frequency::Weekly => FREQUENCY_WEEKLY,
    }
}

pub fn channel(channel: Channel) -> &'static str {
    match channel {
        Channel::Stable => CHANNEL_STABLE,
        Channel::Beta => CHANNEL_BETA,
    }
}

/// The tray's update entry.
pub fn tray(phase: &Phase) -> String {
    match phase {
        Phase::Ready(release) | Phase::Restarting(release) => fill(TRAY_READY, &release.version),
        phase => match phase.release() {
            Some(release) => fill(TRAY_AVAILABLE, &release.version),
            None => CHECK.to_string(),
        },
    }
}
