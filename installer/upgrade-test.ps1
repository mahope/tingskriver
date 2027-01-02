<#
.SYNOPSIS
  Upgrade from a published version to this build and back again on Windows,
  with synthetic meetings, notes, recordings, dictations, shortcuts and AI
  providers that must survive both ways.
  Used by .github/workflows/upgrade-test.yml.

.DESCRIPTION
  1. Install the published version and give it a database and recordings.
  2. Let its own updater download this build from a local folder and install it
     at the next start.
  3. Uninstall, install the published version again and start it on the newer
     database, as a user who wants to go back would.
  4. Start the published version on the copy this build kept of the database.
  5. Put the newer database back and install this build again.
  After every step installer/upgrade_data.py compares each row and file.
  Refuses to run on a machine that has the app or its data.
#>
param(
  [Parameter(Mandatory = $true)] [string] $OldSetup,
  [Parameter(Mandatory = $true)] [string] $OldVersion,
  [Parameter(Mandatory = $true)] [string] $OldCore,
  [Parameter(Mandatory = $true)] [string] $NewFiles,
  [Parameter(Mandatory = $true)] [string] $NewVersion,
  [string] $OutputDir = 'upgrade-out'
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$installDir = Join-Path $env:LOCALAPPDATA 'TingskriverApp'
$exe = Join-Path $installDir 'current\tingskriver-app.exe'
$uninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\TingskriverApp'
$dataDir = Join-Path $env:APPDATA 'dk.mahoje.tingskriver'
$logFile = Join-Path $env:LOCALAPPDATA 'dk.mahoje.tingskriver\logs\tingskriver-app.log'
$backups = Join-Path $dataDir 'backups'
$OldMigrations = Join-Path $OldCore 'migrations'
$recordings = Join-Path ([Environment]::GetFolderPath('MyMusic')) 'tingskriver-recordings'
$newMigrations = Join-Path $PSScriptRoot '..\crates\tingskriver-core\migrations'
$dataScript = Join-Path $PSScriptRoot 'upgrade_data.py'

New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
$snapshot = Join-Path (Resolve-Path $OutputDir).Path 'snapshot.json'

function Fail([string] $text) { throw "UPGRADE TEST FAILED: $text" }
function Read-Log { if (Test-Path $logFile) { return [string](Get-Content -Raw -Encoding utf8 $logFile) } return '' }

function Wait-Until([scriptblock] $condition, [int] $seconds) {
  $deadline = (Get-Date).AddSeconds($seconds)
  while ((Get-Date) -lt $deadline) {
    if (& $condition) { return $true }
    Start-Sleep -Milliseconds 500
  }
  return [bool](& $condition)
}

function Stop-App {
  Get-Process -Name 'tingskriver-app' -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
  if (-not (Wait-Until { -not (Get-Process -Name 'tingskriver-app' -ErrorAction SilentlyContinue) } 30)) { Fail 'The app did not stop' }
}

function Install([string] $setup) {
  $process = Start-Process -FilePath $setup -ArgumentList '--silent' -PassThru
  $null = $process.Handle
  if (-not $process.WaitForExit(180000)) { $process.Kill(); Fail "$setup did not finish" }
  if ($process.ExitCode -ne 0) { Fail "$setup exited with $($process.ExitCode)" }
  if (-not (Wait-Until { (Test-Path $uninstallKey) -and (Test-Path $exe) } 60)) { Fail 'The app is not installed' }
  Start-Sleep -Seconds 2
  Stop-App
}

function Uninstall {
  Stop-App
  $process = Start-Process -FilePath (Join-Path $installDir 'Update.exe') -ArgumentList '--uninstall', '--silent' -PassThru
  $null = $process.Handle
  if (-not $process.WaitForExit(180000)) { $process.Kill(); Fail 'The uninstaller did not finish' }
  if (-not (Wait-Until { -not (Test-Path $installDir) -and -not (Test-Path $uninstallKey) } 60)) { Fail 'The app is still installed' }
}

# Starts the app, waits for a line in the part of the log it writes, and
# requires it to keep running. Returns that part of the log.
function Start-App([string] $line, [int] $seconds) {
  $before = (Read-Log).Length
  Start-Process -FilePath $exe -ArgumentList '--hidden' | Out-Null
  $fresh = { $text = Read-Log; $text.Substring([Math]::Min($before, $text.Length)) }
  if (-not (Wait-Until { (& $fresh).Contains($line) } $seconds)) {
    Write-Host (& $fresh)
    Fail "No '$line' in the log within $seconds s"
  }
  Start-Sleep -Seconds 10
  if (-not (Get-Process -Name 'tingskriver-app' -ErrorAction SilentlyContinue)) { Fail 'The app did not keep running' }
  return (& $fresh)
}

function Invoke-Data([string[]] $arguments) {
  & python -X utf8 $dataScript @arguments --data $dataDir --recordings $recordings --snapshot $snapshot
  if ($LASTEXITCODE -ne 0) { Fail "upgrade_data.py $($arguments[0]) failed" }
}

# The one copy of the database from before the upgrade. The published version
# may have put copies of its own next to it.
function Get-UpgradeCopy {
  $folders = @(Get-ChildItem $backups -Directory -Filter 'before-upgrade-*')
  if ($folders.Count -ne 1 -or $folders[0].Name -notmatch '^before-upgrade-\d+-to-\d+$') {
    Fail "Expected one copy from before the upgrade, found: $($folders.Name -join ', ')"
  }
  return Join-Path $folders[0].FullName 'meeting_minutes.sqlite'
}

# Moves the database, with its -wal and -shm files, as the guide in
# docs/database-migrationer.md says.
function Move-Database([string] $from, [string] $to) {
  New-Item -ItemType Directory -Force -Path $to | Out-Null
  Get-ChildItem $from -File -Filter 'meeting_minutes.sqlite*' | Move-Item -Destination $to
}

try {
  foreach ($path in @($installDir, $uninstallKey, $dataDir, $recordings, (Join-Path $env:LOCALAPPDATA 'Tingskriver'))) {
    if (Test-Path $path) { Fail "$path exists. Run this on a clean runner or VM." }
  }
  $newSetup = Join-Path $NewFiles 'Tingskriver-Setup.exe'

  Write-Host "== 1. Install $OldVersion with a user's data"
  $env:TINGSKRIVER_UPDATE_FEED = 'off'
  Install $OldSetup
  Invoke-Data @('seed', '--migrations', $OldMigrations, '--store', (Join-Path $OldCore 'src\dictation\store.rs'))
  $log = Start-App 'Database opened' 60
  if (-not $log.Contains("Tingskriver $OldVersion (GPUI) starting")) { Fail "The installed app is not $OldVersion" }
  Stop-App
  Invoke-Data @('check', '--migrations', $OldMigrations)

  Write-Host "== 2. $OldVersion updates itself to $NewVersion"
  $env:TINGSKRIVER_UPDATE_FEED = (Resolve-Path $NewFiles).Path
  Start-App "update: ReadyAtRestart { version: `"$NewVersion`" }" 240 | Out-Null
  Stop-App
  # This start installs the update and is replaced by the new version.
  Start-App "Tingskriver $NewVersion (GPUI) starting" 180 | Out-Null
  Stop-App
  $env:TINGSKRIVER_UPDATE_FEED = 'off'
  Start-App 'Database opened' 60 | Out-Null
  Stop-App
  Invoke-Data @('check', '--migrations', $newMigrations, '--model', 'gpt-6-luna')
  $copy = Get-UpgradeCopy
  $copyHash = (Get-FileHash $copy).Hash

  Write-Host "== 3. Back to $OldVersion"
  Uninstall
  Invoke-Data @('check', '--migrations', $newMigrations)
  Install $OldSetup
  # The older version does not know the newer database. It must say so and
  # leave it alone.
  $log = Start-App 'Database failed to open' 60
  if (-not $log.Contains("Tingskriver $OldVersion (GPUI) starting")) { Fail "The installed app is not $OldVersion" }
  Write-Host "$OldVersion refuses the newer database: meetings are not shown until the newer version is back."
  Stop-App
  Invoke-Data @('check', '--migrations', $newMigrations)

  Write-Host "== 4. $OldVersion on the copy from before the upgrade"
  $aside = Join-Path $env:TEMP 'tingskriver-newer-database'
  Move-Database $dataDir $aside
  Copy-Item $copy -Destination $dataDir
  Start-App 'Database opened' 60 | Out-Null
  Stop-App
  Invoke-Data @('check', '--migrations', $OldMigrations, '--model', 'gpt-4o-2024-11-20', '--copy')

  Write-Host "== 5. The newer database and $NewVersion again"
  Move-Database $dataDir (Join-Path $env:TEMP 'tingskriver-older-database')
  Move-Database $aside $dataDir
  Uninstall
  Install $newSetup
  $log = Start-App 'Database opened' 60
  if (-not $log.Contains("Tingskriver $NewVersion (GPUI) starting")) { Fail "The installed app is not $NewVersion" }
  Stop-App
  Invoke-Data @('check', '--migrations', $newMigrations, '--model', 'gpt-6-luna')
  if ((Get-FileHash (Get-UpgradeCopy)).Hash -ne $copyHash) { Fail 'The copy from before the upgrade was changed' }

  Write-Host "UPGRADE TEST PASSED ($OldVersion -> $NewVersion -> $OldVersion -> $NewVersion)"
  exit 0
}
catch {
  Write-Host "::error::$($_.Exception.Message)"
  exit 1
}
finally {
  Get-Process -Name 'tingskriver-app' -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
  if (Test-Path $logFile) { Copy-Item $logFile -Destination (Join-Path $OutputDir 'tingskriver-app.log') -Force }
}
