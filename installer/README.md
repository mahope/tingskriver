# installer

The Windows installer and updater for the GPUI app (`crates/tingskriver-app`), built with [Velopack](https://docs.velopack.io). It replaces the Tauri updater and the NSIS installer (docs/SPEC.md, D6). Until the move described below, the Tauri app is still released from `frontend/` through `.github/workflows/release.yml`.

| Piece | Where |
|---|---|
| Packing (`vpk pack`) | `installer/pack.ps1` |
| CI and GitHub Release | `.github/workflows/app-release.yml` |
| Hooks and update checks in the app | `crates/tingskriver-app/src/update.rs` |
| What the hooks do (start with Windows, leftovers, user data) | `crates/tingskriver-core/src/install/` |

## What gets installed

`Tingskriver-Setup.exe` installs per user, without administrator, into `%LOCALAPPDATA%\TingskriverApp`:

```
%LOCALAPPDATA%\TingskriverApp\
  Update.exe                  Velopack's updater and uninstaller
  current\tingskriver-app.exe the app (plus licences); replaced on update
  packages\                   the installed full package, the base for deltas
```

The pack id `TingskriverApp` never changes: updates, the install folder and the uninstall entry (`HKCU\...\Uninstall\TingskriverApp`) are keyed by it. It differs from the Tauri app's folder and uninstall key (`Tingskriver`) on purpose, so the two can sit side by side during the move. Velopack creates the shortcuts `Tingskriver` on the Desktop and in the Start menu. The Tauri installer's shortcuts have the same name and are overwritten.

The user's data is not in the install folder and is never touched by an update: meetings, settings and models in `%APPDATA%\dk.mahoje.tingskriver`, logs in `%LOCALAPPDATA%\dk.mahoje.tingskriver\logs`, API keys in Credential Manager (`Tingskriver/…`).

## Hooks

Velopack starts the app with a hook argument and waits for it to exit (`tingskriver_app::update::handle_installer_events`, the first thing `run()` does):

| Hook | What the app does |
|---|---|
| after install | Start with Windows: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Tingskriver` = `"…\current\tingskriver-app.exe" --hidden`. Removes leftovers of earlier builds. |
| after update | Removes leftovers again. The Run value is only rewritten if it exists and points elsewhere, so a user who turned it off keeps it off. |
| before uninstall | Removes the Run value. Deletes the user's data and `Tingskriver/*` credentials only when the marker file `%APPDATA%\dk.mahoje.tingskriver\slet-data-ved-afinstallation` exists (`tingskriver_core::install::user_data::set_remove_on_uninstall`). Otherwise everything stays for a reinstall. |

Open: nothing in the app calls `set_remove_on_uninstall` yet, so the user cannot choose to have their data deleted without creating the marker file by hand. The acceptance criterion "uninstalling keeps user data and keys unless the user chooses otherwise" is only half met until the settings page offers the choice (follow-up issue).

Leftovers of earlier builds (`tingskriver_core::install::legacy`): before 0.5.0-dev.1 the Tauri app was built as `meetily.exe` in `%LOCALAPPDATA%\Tingskriver`, and the rename left the old exe next to `tingskriver.exe`. The hooks remove

- `meetily.exe` lying next to `tingskriver.exe` in `%LOCALAPPDATA%\Tingskriver` or `%LOCALAPPDATA%\Programs\Tingskriver`,
- shortcuts (`.lnk`) in the Start menu, its `Startup` folder, `Start Menu\Programs\Tingskriver`, `…\meetily` and on the Desktop that point to a `meetily.exe` that no longer exists,
- `HKCU\…\Run` values that start a `meetily.exe` that no longer exists,
- `HKCU\…\Uninstall` entries that mention meetily and whose uninstaller is gone.

A working upstream Meetily installation (exe and uninstaller still there) is left alone.

The install and update hooks also register the per-user `tingskriver://` URL
protocol; uninstall removes it. Commands, exit codes and security are described
in [docs/kommandolinje.md](../docs/kommandolinje.md).

## Updates

The user decides under Indstillinger > Generelt > Opdateringer whether the app looks for updates by itself, how often and in which channel (`updates.json` in the data folder, `tingskriver_core::updates::settings`). By default it checks GitHub Releases 60 s after start and then every 6 hours (`update::start`, only in an installed copy, only in the primary instance). The phases and what blocks an update are a pure state machine, `tingskriver_core::updates::flow`; `update.rs` runs it with Velopack. The feed is the `releases.win.json` asset of each of the ten newest releases in the repo, joined; Velopack's GitHub source asks for ten (`per_page=10`) and only then drops pre-releases for a release build. A few Tauri releases in between do no harm, but if the newest Velopack release is not among the ten newest releases of any kind (or, for a release build, the newest stable Velopack release is not among them), the app cannot see it: it logs a warning and the phase is `NoReleaseFound`, not "up to date". So keep fewer than ten Tauri or pre-releases between two Velopack releases until the move below, after which only Velopack releases are published. A fixed feed (a `releases.win.json` at a stable URL) would remove the limit and is worth it if the two release tracks keep running side by side. A newer version is only announced. "Hent og installér" downloads it in the background, as a delta package when the release has one for the installed version, otherwise as the full package. "Genstart nu" starts Velopack's updater and closes the app, but never while a recording, a dictation, the finishing of a recording or an import runs; new recordings are blocked first, so none can start in between. Otherwise it is installed the next time the app starts as the only instance (`update::apply_pending_update`, after the single-instance check: Velopack's updater waits for the process to exit, installs and restarts the app with the same arguments, so a `--hidden` start stays hidden). A second launch, such as opening the window from the Start menu while the app runs in the tray, only hands over to the running instance and never applies the update, so a recording is never cut off. Velopack checks the size and checksum of a package before it counts as downloaded; the packages have no code signature yet (#62).

There is one Velopack channel (`win`). "Beta" also offers GitHub pre-releases, "Stabil" only releases. Until the user chooses, a build with a version suffix (`0.5.1-dev.1`) follows beta and a release build follows stable. Changing to stable never downgrades: the installed version stays until a newer release comes. Auto-update only ever moves to a higher version.

`TINGSKRIVER_UPDATE_FEED` overrides the feed for tests: `off`, a folder with release files, or an `http(s)` URL to such a folder. `TINGSKRIVER_UPDATE_DOWNLOAD=1` makes the automatic check download what it finds; `smoke-test.ps1` sets it, because no user is there to press the button.

The release notes in the update dialog come from the package (`pack.ps1 -ReleaseNotes`): `docs/changelog/<version>.da.md` if it exists, otherwise `docs/changelog/<version>.md`.

## Releasing

Pre-releases (`-dev.N`) are normally published automatically every 8 hours when `main` has changed and its CI is green; see [docs/auto-release.md](../docs/auto-release.md) (switch off with the repository variable `AUTO_RELEASE=false`). The manual steps below are for stable versions and for anything the automation does not cover.

1. Set `version` in `[workspace.package]` in the root `Cargo.toml` (0.5.x PATCH steps, see SPEC; a `-dev.N` suffix for test builds), commit and push.
2. Tag and push: `git tag app-v0.5.1-dev.1 && git push origin app-v0.5.1-dev.1`. The workflow fails if the tag and the workspace version differ.
3. `app-release.yml` builds the app with the same portable CPU baseline as the Tauri installer, downloads the previous Velopack release's full package so vpk can build a delta, packs, and publishes a GitHub Release with `Tingskriver-Setup.exe`, `TingskriverApp-<version>-full.nupkg`, `TingskriverApp-<version>-delta.nupkg` (from the second release on) and `releases.win.json`. Versions with a suffix become pre-releases. The release is never marked latest (see the move below).

Branch pushes that touch the installer files, and manual runs (`workflow_dispatch`) on branches, build a full package as the artifact `tingskriver-app-velopack-<version>-<sha>` without publishing or downloading previous releases. This also works when the workspace version has already been published. Only tag releases build deltas against the newest published release.

Locally on Windows (the vpk version must equal the `velopack` crate in `crates/tingskriver-app/Cargo.toml`):

```powershell
dotnet tool install -g vpk --version 1.2.161
cargo build --release -p tingskriver-app
pwsh installer/pack.ps1 -Version 0.5.1-dev.1 -Exe target/release/tingskriver-app.exe
# installer/Releases/upload/ holds the release files
```

## Automatic smoke test in CI

`.github/workflows/installer-smoke.yml` runs on `app-v*` tags, on pull requests that touch `installer/`, by hand, and as a `workflow_call` (pass `package-artifact` to test a package that is already built). On a clean `windows-latest` runner, `installer/smoke-test.ps1` refuses to run over an existing installation, installs with `--silent`, checks the uninstall entry and the `Run` value, runs `tingskriver-app --diagnose --json`, keeps the app alive for 20 s, uninstalls silently, and checks that the program folder and the `Run` value are gone while `%APPDATA%\dk.mahoje.tingskriver` and Credential Manager keys stay (synthetic ones). The installer's SHA-256 is uploaded as `Tingskriver-Setup.exe.sha256` in the `installer-smoke-files` artifact; on failure the same artifact holds the app log, the installer output and the newest Application event log errors. A second job corrupts the installer and requires the smoke test to fail in the install step.

It does not cover: upgrade from the Tauri NSIS install, real audio devices and GPUs, a real sign-out and sign-in, or the Start menu and Desktop shortcuts. Those still need the manual VM test below (issues #22 and #45).

## Testing on a clean Windows VM

Updates without publishing a release: build two versions (bump the workspace version, push the branch, download both artifacts) and point the installed app at a folder with the newer one's files. Branch builds produce full packages only. To test a delta update, publish both versions as `app-v…-dev.N` pre-releases instead.

1. Run `Tingskriver-Setup.exe` of the older version as a normal user. No UAC prompt should appear. Check: `%LOCALAPPDATA%\TingskriverApp\current\tingskriver-app.exe` exists, Start menu and Desktop have "Tingskriver", `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` has `Tingskriver` with `--hidden`, and the log `%LOCALAPPDATA%\dk.mahoje.tingskriver\logs\tingskriver-app.log` has `installer install:` lines.
2. Sign out and in: the app runs hidden (no window, process in Task Manager); starting it from the Start menu shows the window.
3. Copy the newer version's `*-full.nupkg`, `*-delta.nupkg` and `releases.win.json` into `C:\feed` (with only the newer release's feed in the folder; the older full package is not needed). Set `setx TINGSKRIVER_UPDATE_FEED C:\feed`, start the app and wait a minute: a notification, the dot on Indstillinger and the tray menu show the new version, and the log says `update: Available`. Press "Hent og installér": the dialog shows the size, the notes and the progress, and the log `update: downloading <version> (1 delta packages)` and then `ReadyAtRestart`. Start a recording and press "Genstart nu": the dialog says that it waits, and the app keeps recording. Stop, wait until the meeting is finished, and answer the notification with "Se detaljer" and "Genstart nu". Repeat with dictation, and once with "Genstart senere" and a normal quit and start. Go through the dialog once with Tab, Shift+Tab, Enter and Escape and with Narrator (UIA). Each time the app starts the new version (`Tingskriver <version> (GPUI) starting` in the log), and meetings and settings are still there. Remove the variable again with `reg delete HKCU\Environment /v TINGSKRIVER_UPDATE_FEED /f`.
4. Uninstall from Settings → Apps. `%LOCALAPPDATA%\TingskriverApp` and the Run value are gone; `%APPDATA%\dk.mahoje.tingskriver` and the `Tingskriver/…` entries in Credential Manager are still there.
5. Leftovers: on a machine with the old Tauri 0.5.0-dev.0 install updated to a later Tauri build (`%LOCALAPPDATA%\Tingskriver\meetily.exe` next to `tingskriver.exe`), installing removes `meetily.exe` and shortcuts that pointed to it; the log lists each removal.

The real GitHub feed is tested the same way with a published `app-v…-dev.N` pre-release instead of `C:\feed`.

## Move from Tauri

Existing users have the Tauri app from the NSIS installer in `%LOCALAPPDATA%\Tingskriver`, and its updater reads `https://github.com/mahope/tingskriver/releases/latest/download/latest.json`. That is why Velopack releases are never marked latest: until the move, the newest Tauri release must stay latest.

1. **In the last Tauri release** (NSIS, through the Tauri updater as usual; `frontend/src-tauri/src/move_to_gpui.rs`; the code is on `main`, but the release is not published yet, see "Publishing the last Tauri release" below). Only in Windows release builds running from `%LOCALAPPDATA%\Tingskriver`, and not when `TINGSKRIVER_NO_MIGRATE` is set. 30 s after start, in the background and only while nothing is recorded, encoded, retranscribed or imported, the app:
   - picks the highest `app-v*` version (pre-releases included, drafts not) among `GET /repos/mahope/tingskriver/releases?per_page=30` and downloads its `Tingskriver-Setup.exe` to `%TEMP%\tingskriver-move`, checking that the file is not empty and has the size GitHub reports;
   - runs it with `--silent` (Velopack then does not start the app) and waits, at most 5 minutes, for the uninstall entry `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\TingskriverApp`. If the GPUI app is already installed, this step is skipped;
   - waits for a recording (and its encoding) to finish, blocks new recordings until it exits (under the same lock that starting a recording holds), starts a copy of its own exe, `%TEMP%\tingskriver-move\tingskriver-move.exe --finish-move-to-gpui <pid>`, and exits.

   The copy is needed because the NSIS uninstaller kills every running `tingskriver.exe` of the user. Once the Tauri app has exited, the helper runs `uninstall.exe /S _?=%LOCALAPPDATA%\Tingskriver` (in place, so it can be waited for) and removes the leftover `uninstall.exe` and the empty folder. If `Tingskriver.lnk` is then missing in the Start menu or on the Desktop, it runs `Tingskriver-Setup.exe --silent` once more (a failed run is logged; the GPUI app itself is installed by then). The NSIS uninstaller also deletes `HKCU\…\Run\Tingskriver`, which the GPUI installer had just pointed at the new app, so the helper writes it again. Last it starts `%LOCALAPPDATA%\TingskriverApp\current\tingskriver-app.exe` (the Tauri app, if that fails and it is still there) and has `cmd` delete `%TEMP%\tingskriver-move` after it exits. Everything is logged in `tingskriver.log` with the prefix `move to GPUI:`.

   The data folders are shared, so nothing is copied. Once the Tauri app has exited, the helper notes every file in `%APPDATA%\dk.mahoje.tingskriver` and copies the database to `%TEMP%\tingskriver-move-database-backup\database-<id>` (outside the data folder, so an uninstaller wiping that folder cannot take it along) (`tingskriver_core::install::tauri_data`). After the uninstall it compares the folder with that list and logs `the data folder is intact`, or what is missing; a deleted database is copied back from the backup. The GPUI app upgrades the database schema at its first start, with a backup of its own (docs/database-migrationer.md). `crates/tingskriver-core/tests/tauri_move.rs` runs this on a seeded Tauri data folder (older schema with meetings and settings, settings stores, models, a recording). On any failure before the hand-off the Tauri app keeps running and tries again at its next start. The Velopack installer must exit with success, not only write its uninstall entry. If the uninstall fails and `tingskriver.exe` is still there, the helper starts the Tauri app again with `TINGSKRIVER_NO_MIGRATE` set for that run (so a failing uninstall does not repeat every minute); its next start tries again. The GPUI installer has by then pointed the shortcuts and `Run\Tingskriver` at the GPUI app, so that next Tauri start may not come by itself: the log then shows the error, and both apps are installed until it does. The tauri-bundler version in use (`@tauri-apps/cli` 2.11.1) only deletes shortcuts that point to `tingskriver.exe`, so the reinstall should not be needed; it is there in case Velopack's shortcuts were not written. Not verified on a VM yet (the CI smoke test above does not cover the NSIS upgrade): run the steps in "Testing the move" below before the release is published (issue #282).
2. Alternative without new Tauri code (not used): point `latest.json` at a signed `Tingskriver-Setup.exe`. Not verified: the Tauri updater starts the file with NSIS arguments (`/P /R`), which Velopack's Setup.exe may reject.
3. Follow-up, once the Tauri users have moved (issue #282): Velopack releases may be marked latest (drop `--latest=false` in `app-release.yml`), and `release.yml` and the Tauri updater can go.

### Publishing the last Tauri release

Tauri users are stuck on 0.5.0-dev.2 until a release with the move is the one marked Latest: their updater reads `releases/latest/download/latest.json`. The number 0.5.0-dev.3 went to a GPUI release (`app-v0.5.0-dev.3`), so the Tauri release needs a new one.

1. Run "Testing the move" below on a clean VM first. The move uninstalls the Tauri app and has not been verified there (#22, #45).
2. Pick a version higher than every `v*` and `app-v*` tag. `python3 scripts/auto_release.py` takes the highest version over both tag families when it numbers a release, so the next automatic release skips a version used by a `v*` tag; pick the highest tag plus one PATCH step or `-dev.N` step. Set it as `version` in `[workspace.package]` in the root `Cargo.toml` (the Tauri build uses the workspace version and `windows-build.yml` fails if the tag differs), commit and push to `main`.
3. `git tag v<version> && git push origin v<version>`. `release.yml` publishes it as a normal release (not draft, not pre-release), which makes it Latest, so `latest.json` is served to the Tauri updater. Check `https://github.com/mahope/tingskriver/releases/latest/download/latest.json` shows that version.
4. Wait for the Tauri users to move (the log line `move to GPUI: Tauri app uninstalled`). Then do step 3 above: drop `--latest=false` in `app-release.yml` and remove `release.yml`.

Single user who cannot wait: install `Tingskriver-Setup.exe` from the newest `app-v*` release, then uninstall the old app under Settings, Apps. The data folders are shared, so meetings and settings carry over.

### Testing the move

On a clean Windows VM: install the Tauri 0.5.0-dev.2 NSIS installer, start it, then let the Tauri updater install 0.5.0-dev.3 (or install the 0.5.0-dev.3 NSIS installer over it). Within a minute of the start the log `%LOCALAPPDATA%\dk.mahoje.tingskriver\logs\tingskriver.log` shows `move to GPUI: starting`, the download, `GPUI app installed`, `helper running`, `Tauri app uninstalled` and `started …tingskriver-app.exe`. Check: the GPUI app runs, `%LOCALAPPDATA%\Tingskriver` is gone, Settings → Apps lists only the GPUI app, Start menu and Desktop have one "Tingskriver" that starts the GPUI app, `HKCU\…\Run\Tingskriver` points at `tingskriver-app.exe --hidden`, and meetings and settings are still there. Before starting, put some data in: a few meetings, a changed setting, a downloaded model. After the move the log also shows `data folder has N files` and `the data folder is intact`, `%TEMP%\tingskriver-move-database-backup\database-<id>` holds a copy of the database from before the move, and the meetings, the setting and the model are still there. Repeat once with a recording running at start: nothing happens until it is stopped and encoded. With `setx TINGSKRIVER_NO_MIGRATE 1` nothing happens at all.

Until the GPUI app is ready, the Tauri app itself can be shipped through Velopack: `pack.ps1 -Exe …\tingskriver.exe -Extra <sidecars> -SkipVeloAppCheck`. Its exe does not handle Velopack's hooks, so the Tauri crate needs `velopack::VelopackApp::build().run()` first in `main` before such a package is released; without it, the install hook would start the app with a window.
