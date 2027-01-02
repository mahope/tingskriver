# CI: scope, lint gates and measurements

Issues #187 (lint only what changed) and #192 (measure, scope by path, test scheduled workflows).

## What runs when

| Workflow | Trigger | Jobs |
|---|---|---|
| `rust.yml` | every push | `scope` (1 min), `workflows` (checks, 1 min), `lint`, `windows`, `linux-core`, `windows-gpui-app`, `cargo-deny`, `xwin-check` |
| `branch-build.yml` | push to any branch except `main` | `scope`, Windows installer, device switching tests |
| `wer.yml`, `search-benchmark.yml`, `ydeevne-port.yml` | own path filters | unchanged, except `wer.yml` now cancels superseded runs on branches |

**Order and cancelling in `rust.yml`**: the two Windows jobs (`windows`, `windows-gpui-app`) need only `scope`, so they run alongside format and clippy. Since 13/11-26 they no longer wait for `lint`: they are the longest path to a green `main`, and the Linux jobs now run on the self-hosted runners, so fewer jobs compete for the hosted Windows runners. The price is that a lint error on a branch also uses two Windows runners until the branch is fixed; watch the Windows queue (see the queue measurement below) and put `needs: [scope, lint]` back if it grows. On branches other than `main` a newer push cancels the older `Rust` run (only the tip is merged). On `main` every commit has its own concurrency group, so merges in a row run side by side and each commit gets a finished run for the automatic release. With one shared group, GitHub kept only one pending run, so the third merge in a row cancelled the second one's run.

**Scope** (`.github/scripts/ci-scope.py`): the `scope` job decides whether the Rust and installer jobs run.

- `main` and tags always run everything. The automatic release needs a successful `Rust` push run for every commit on `main`, and `main` keeps the full check.
- Risk: the format gate also runs on `main` (against the previous tip). A merge that brings in an unformatted changed `.rs` file turns that `Rust` run red and holds the automatic release until a later commit fixes the formatting. This is deliberate (`main` keeps the full check); merge only through a green gate.
- Other branches are compared with the merge-base with `origin/main`. The builds are skipped only when *every* changed path is in the skip list: `site/`, `docs/` (except `docs/schemas/`, which core includes with `include_str!`), `apps/android/`, `README.md`, `CONTRIBUTING.md`, `CLAUDE.md`, issue/PR templates and workflows that share no file with the Rust build (`pages.yml`, `wer.yml`, `android*.yml`, ...). Anything else, including `Cargo.toml`, `Cargo.lock`, `deny.toml`, `.github/scripts/`, `rust.yml`, `branch-build.yml`, `windows-build.yml` and new top-level directories, runs the builds.
- A later docs-only push to a branch that changed Rust still builds, because the diff is against `main`, not against the previous push.
- A skipped job counts as passed for required checks, and `scripts/ci-status.sh` treats `skipped` as success.
- If the change set cannot be computed the builds run.

To add a path to the skip list, edit `SKIP_PREFIXES`, `SKIP_FILES` or `SKIP_WORKFLOWS` in `ci-scope.py` and the test in `scripts/tests/test_ci_scope.py`.

## Lint gates (#187)

- **rustfmt on changed files**: `.github/scripts/check-fmt-changed.sh <base>` runs `rustfmt --check` on the `.rs` files changed against the base and fails only on diffs in those files. `rustfmt` follows `mod` declarations, so a changed `mod.rs` also reports its children; those reports are filtered out by file name. (`skip_children=true` is accepted on the current stable toolchain, but it is a nightly setting, so the gate does not rely on it.) `--check` never writes, so the working tree is untouched. Untouched, unformatted files do not fail. Tested in `scripts/tests/test_fmt_changed.sh` (a new unformatted file fails, untouched files and untouched children do not, the working tree is unchanged).
- **clippy ratchet**: `.github/clippy-crates.txt` lists the crates that must pass `cargo clippy --all-targets -- -D warnings` (`--no-deps`, so the unclean `tingskriver-core` is not linted through its dependents). Add a crate with one line when it is clean; never remove one to get green. Today: `tingskriver-overlay`, `tingskriver-host` (Linux targets; `#[cfg(windows)]` code is covered by `cargo xwin check`, not by clippy).

Run both locally:

```bash
.github/scripts/check-fmt-changed.sh origin/main
.github/scripts/clippy-ratchet.sh
```

## Scheduled and reusable workflows (#192)

`scripts/check-workflows.py` runs in the `workflows` job on every push. It fails when a workflow lacks top-level `permissions`, when a `schedule` workflow has no `workflow_dispatch`, when a job that calls a local reusable workflow grants less than the callee asks for (workflow or job level), or when `needs:` names an unknown job. That is the failure that PR CI cannot see: a cron run that dies at start-up.

After any change to `permissions:` or a reusable workflow, also run the scheduled workflow by hand: `gh workflow run recording-soak.yml --ref <branch>` (the other `workflow_dispatch` workflows as relevant) and check that it starts. This PR changes no `permissions:` blocks.

## Measurements

`scripts/ci-minutes.sh <workflow.yml> [runs]` prints wall time and runner minutes (sum of job durations) for the newest successful runs and the medians. It needs one API call per run, so use a `GITHUB_TOKEN` instead of the shared unauthenticated quota.

**Status of acceptance criterion "baseline and after figures in docs/": partly met.** Wall times are measured; runner minutes are not (no token in the job environment), and the "after" figures are estimates. Run `scripts/ci-minutes.sh` with a `GITHUB_TOKEN` and fill in the table before treating #192 as closed.

Baseline, 5/11-26, the 10 newest successful push runs of each workflow (one API call each). Wall time is run creation to last update, so it **includes queue time**; runner minutes were not available within the unauthenticated quota and are listed as "not measured" rather than guessed.

| Workflow | Median wall | Fastest | Slowest | Runner minutes |
|---|---|---|---|---|
| `rust.yml` | 25.7 min | 11.4 | 38.2 | not measured, run `scripts/ci-minutes.sh rust.yml` |
| `branch-build.yml` | 33.7 min | 19.2 | 51.0 | not measured, run `scripts/ci-minutes.sh branch-build.yml` |

Queue on the same day (the 100 newest runs, 17:40 UTC): 20 `Rust` runs and 18 `Branch build` runs queued or pending, plus 33 queued `WER regression` runs. Every push triggers one `Rust` and one `Branch build` run, and two Windows jobs in `Rust` plus the installer build compete for the Windows runners, which is why the wall time is mostly waiting.

Expected effect (estimated from the structure, not yet measured; fill in the "after" row from `ci-minutes.sh` once this has been on `main` for a while):

| Change | Effect |
|---|---|
| Push that only touches `site/`, `docs/` etc. on a branch | `Rust` and `Branch build` finish in about a minute on Linux and take no Windows runner time (before: both full builds, median 26 and 34 min wall) |
| `wer.yml` cancels superseded branch runs | at most one running and no stale queued WER run per branch and event |
| fmt/clippy gate | one extra Linux job in parallel with the Windows jobs; it does not extend the critical path (the Windows jobs are the longest) |

Parallelism was not raised. Raising it on Windows runners needs a test on those runners first (#192).

## GPUI release gates (#243, #188)

`app-release.yml` calls `velopack-package.yml`, the single definition of the
Windows build, portable CPU check, ONNX staging and Velopack packaging. The
artifact name includes the version and commit. Tag runs download previous
packages for deltas; branch/PR builds produce only a full package.

A tag (including a manual dispatch on a tag) first creates a **draft** with the
exact contents of `docs/changelog/<version>.md` followed by the fixed
installation and SmartScreen notes in `installer/release-notes.md`. The
automation compares only the changelog portion of the description. Drafts do
not appear in the public Velopack feed. The tag must match the workspace
version and its peeled commit must be an ancestor of `origin/main`.
`publish` requires successful `draft`, `performance` and `smoke` jobs and checks
main ancestry and draft status again before promotion. A failed gate leaves
the draft unpublished. To retry after creating a draft, delete that draft
manually before rerunning the workflow; never move the tag or overwrite a
published release.

The performance job tests the gate and README figures for every release.
Stable releases additionally require the approved reference measurement in
`docs/changelog/<version>.performance.json` and run the release profile against
`docs/ydeevne-baseline.json`. Missing input, missing baseline and regressions
fail closed. Follow [the checklist](release-checkliste.md) for manual approval.
Pre-releases retain their existing exemption from manual reference measurement;
they still require the changelog, smoke test and main ancestry checks.

`installer-smoke.yml` is called with the exact package artifact from this run;
it never rebuilds that release. Both the normal installation test and the
corrupted-installer negative control must pass. PRs touching `installer/**`,
`crates/tingskriver-core/src/install/**`, `crates/tingskriver-app/src/update.rs`
or the release workflows run smoke tests with a package from the same shared
builder. Independent branch packaging runs may also run; they are not inputs
to the release gate.

`AUTO_RELEASE=false` still disables only scheduled automatic releases. Manual
auto-release dispatch keeps its existing dry-run default and ignores that
variable. Manual tags and app-release dispatch are unaffected. Stable releases
are never created by the automatic version scheduler. Pre-releases keep their
suffix and GitHub pre-release flag; all GPUI releases keep `latest=false` so
the legacy Tauri updater is unaffected.

Without a real tag, PR CI cannot exercise draft creation/promotion, GitHub
release asset delivery, delta generation against a published predecessor, or
installing the previous version and checking that the public feed offers the
new one. After promotion, `update-smoke` installs the highest lower published
version in the same channel on a clean Windows runner and runs the existing
installer smoke script. It requires the predecessor's anonymous GitHub updater
to log `ReadyAtRestart` for exactly the new version within ten minutes, then
skips current-version hook, diagnose and uninstall requirements using
`-PreviousVersion`. Failed checks retry with exponential backoff (15–120 s),
restarting the old app to trigger another check within the ten-minute budget.
Logs distinguish request/download failures from a feed that does not offer
the new version. No feed override is used. Pre-releases
use a pre-release predecessor because stable builds cannot see pre-releases;
a missing compatible predecessor fails the job. Diagnostics are uploaded as
`published-update-smoke-files`. A failed after-check turns the workflow red but
does not unpublish the release; investigate before releasing again. The
auto-release script also verifies published assets/feed through the API.
No tag or release is created by local workflow validation.

The automatic release command waits 210 minutes by default: 120 minutes for
packaging, 30 for smoke tests and 25 for the published-update check, plus
35 minutes of margin for orchestration and runner queues.

## Linux jobs on a self-hosted runner

GitHub-hosted concurrency for this repository can run out (dozens of queued `Rust`, `Branch build` and `WER regression` runs). The Linux jobs of `rust.yml`, `branch-build.yml`, `wer.yml`, `ydeevne-port.yml` and `search-benchmark.yml` can therefore run on a self-hosted runner. Windows jobs, `pages.yml`, the Android workflows and the release workflows always stay on GitHub-hosted runners.

Those jobs use

```yaml
runs-on: ${{ (github.event_name == 'push' && vars.LINUX_RUNNER) || 'ubuntu-24.04' }}
```

The image is pinned: `whisper-rs 0.13.2` (through `bindgen 0.69.5`) does not compile on Ubuntu 26.04, which `ubuntu-latest` has pointed to since 13 November 2026. `recording-soak.yml` is pinned for the same reason. Raise the version together with `whisper-rs`, not before. The repository variable `LINUX_RUNNER` holds the runner label, `boat-linux`:

- **Variable set**: jobs of `push` runs wait for a runner with that label.
- **Variable unset or empty**: every job runs on the GitHub-hosted image, exactly as before.
- **Not a push** (`pull_request`, `workflow_dispatch`, `schedule`): always GitHub-hosted. A workflow started through `workflow_call` inherits its caller's event, so an in-repo caller started by `push` would send the called jobs to the self-hosted runner too. This repository is public, so code from a fork pull request never reaches the self-hosted runner. Only pushes to branches of this repository, which need write access, do.

Switch back to GitHub-hosted runners at once (queued jobs that already picked a runner keep it, new runs use the hosted image):

```bash
gh variable delete LINUX_RUNNER -R mahope/tingskriver   # or: gh variable set LINUX_RUNNER -b ""
```

Switch to the self-hosted runner:

```bash
gh variable set LINUX_RUNNER -R mahope/tingskriver -b boat-linux
```

Check that a runner with the label is online before setting the variable, otherwise push jobs stay queued:

```bash
gh api repos/mahope/tingskriver/actions/runners --jq '.runners[]|[.name,.status,([.labels[].name]|join(","))]|@tsv'
```

The runner is an Ubuntu 24.04 machine with the GitHub Actions runner as a systemd service, passwordless `sudo` (the jobs run `sudo apt-get install`), a per-user `rustup` (so `dtolnay/rust-toolchain` can install toolchains) and the build packages of the `ubuntu-latest` image that these jobs assume (`build-essential`, `cmake`, `clang`, `libclang-dev`, `libasound2-dev`, `ffmpeg`, `ninja-build`, `python3-yaml`, `python3-jsonschema`, `jq`, `unzip`). The jobs install everything else themselves, as on the hosted image. Two runner instances share one machine, so two jobs can run at once. `apt-get` on the machine is wrapped in `flock`, because two jobs installing packages at the same time raced on the dpkg lock. `actions/checkout` cleans each workspace between jobs, and build folders outside the workspace use `$RUNNER_TEMP`, which the runner empties per job. `~/.cargo/bin` holds symlinks to the system `rustup`, because `Swatinem/rust-cache` with the default `cache-bin` deletes the binaries there on a persistent machine. The machine holds no account tokens or deploy keys; anyone with push access to this repository can run code on it, so keep it that way.

Two details of the hosted image that the runner has to reproduce, in case it is rebuilt:

- `Swatinem/rust-cache` deletes every regular file in `$CARGO_HOME/bin` when a job ends, which removes the `rustup` binary itself. The runner therefore keeps `~/.cargo/bin/*` as symlinks to the system `rustup`, and `RUSTUP_HOME`/`CARGO_HOME` point into the runner user's home (set in the runner's `.env`).
- `wer.yml` sets `CARGO_TARGET_DIR: /home/runner/wer-target`, so `/home/runner` exists and belongs to the runner user.
