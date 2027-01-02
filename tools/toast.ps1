# Closes the window during a recording and reads what Windows itself got to show. Made-up data on a throwaway machine.
param([string] $Exe, [string] $OutputDir)
. (Join-Path $PSScriptRoot 'ui.ps1')
[void][Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]

$data = Join-Path $env:RUNNER_TEMP 'toast-data'
$settings = Join-Path $env:APPDATA 'meetily'
New-Item -ItemType Directory -Force $data, $OutputDir, $settings | Out-Null
$env:TINGSKRIVER_DATA_DIR = $data
$env:TINGSKRIVER_UPDATE_FEED = 'off'
$recordings = Join-Path ([Environment]::GetFolderPath('MyMusic')) 'tingskriver-recordings'
$log = Join-Path $env:LOCALAPPDATA 'dk.mahoje.tingskriver\logs\tingskriver-app.log'
$utf8 = New-Object System.Text.UTF8Encoding $false
function Write-Json([string] $path, $value) { [IO.File]::WriteAllText($path, ($value | ConvertTo-Json -Depth 6), $utf8) }
Write-Json (Join-Path $settings 'notifications.json') @{ manual_dnd_mode = $false
  notification_preferences = @{ show_recording_started = $true; show_recording_stopped = $true } }
Write-Json (Join-Path $data 'onboarding-status.json') @{ status = @{ version = '1.0'; completed = $true; current_step = 4
    model_status = @{ parakeet = 'downloaded'; summary = 'downloaded'; selected_summary_model = 'x' }
    last_updated = '2027-01-02T12:00:00Z' } }
Write-Json (Join-Path $data 'recording_preferences.json') @{ preferences = @{ save_folder = $recordings; auto_save = $true
    file_format = 'mp4'; preferred_mic_device = "$env:MIC_DEVICE (input)"; preferred_system_device = "$env:SYSTEM_DEVICE (output)" } }

$history = [Windows.UI.Notifications.ToastNotificationManager]::History
function Get-Toasts {
  foreach ($toast in $history.GetHistory('dk.mahoje.tingskriver')) { $toast.Content.InnerText }
}
$script:Seen = @()
function Expect-Toast([string] $what, [string] $pattern, [int] $seconds) {
  $found = Wait-For { @(Get-Toasts | Where-Object { $_ -match $pattern }) } $seconds
  $now = @(Get-Toasts)
  $now | ForEach-Object { Write-Host "  Windows has: $_" }
  $script:Seen += $now
  if (-not $found) { Fail "No Windows message: $what" }
  if (@($found).Count -ne 1) { Fail "$(@($found).Count) Windows messages: $what" }
  Write-Host "ok  $what"
}
function Clear-Toasts { $history.Clear('dk.mahoje.tingskriver') }
function Test-Window {
  $condition = New-Object System.Windows.Automation.PropertyCondition $AE::ProcessIdProperty, $script:App.Id
  return $null -ne $AE::RootElement.FindFirst($Tree::Children, $condition)
}
function Send-App([string] $argument) {
  $other = Start-Process $Exe -ArgumentList $argument -PassThru
  if (-not $other.WaitForExit(20000)) { Fail "$argument did not return" }
}
function Set-Microphones([bool] $on) {
  $all = @(Get-PnpDevice -Class AudioEndpoint | Where-Object { $_.InstanceId -match '\{0\.0\.1\.' -and $_.Present })
  foreach ($device in $all) {
    if ($on) { Enable-PnpDevice $device.InstanceId -Confirm:$false } else { Disable-PnpDevice $device.InstanceId -Confirm:$false }
  }
  Write-Host "$($all.Count) microphones $(if ($on) { 'on' } else { 'off' })"
}

try {
  Start-App
  Push-Button (Get-Button '^Start optagelse')
  [void](Get-Button '^Stop og gem' 30)
  Expect-Toast 'started, with the window open' 'Optagelsen er startet' 15
  $script:Window.GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern).Close()
  if (-not (Wait-For { -not (Test-Window) } 15)) { Fail 'The window did not close' }
  Start-Sleep -Seconds 2
  if ($script:App.HasExited) { Fail 'The app ended with its window' }
  Write-Host 'ok  the app records on without its window'

  Clear-Toasts
  Set-Microphones $false
  Expect-Toast 'the microphone is gone, with the window closed' 'problem med optagelsen' 40
  Save-Screen 'microphone-gone'
  Start-Sleep -Seconds 3
  Set-Microphones $true
  Start-Sleep -Seconds 15

  Clear-Toasts
  Send-App '--stop-meeting'
  Expect-Toast 'stopped, with the window closed' 'Optagelsen er stoppet' 30
  $metadata = Wait-For { Get-ChildItem $recordings -Recurse -Filter 'metadata.json' | Where-Object { (Get-Content $_.FullName -Raw) -match '"audio_status"' } } 120
  if (-not $metadata) { Fail 'The recording was not finished' }
  $meeting = Get-Content @($metadata)[0].FullName -Raw -Encoding UTF8 | ConvertFrom-Json
  $gaps = @($meeting.microphone_gaps)
  Write-Host "audio: $($meeting.audio_status), $([math]::Round($meeting.duration_seconds, 1)) s, gaps: $($gaps | ConvertTo-Json -Compress)"
  if ($gaps.Count -ne 1 -or -not $gaps[0].end -or $gaps[0].end -le $gaps[0].start) { Fail 'The meeting does not say when it had no microphone' }
  Write-Host 'ok  the meeting has one gap with a start and an end'

  Clear-Toasts
  Send-App '--start-meeting'
  Expect-Toast 'started, with the window closed' 'Optagelsen er startet' 30
  if (Test-Window) { Fail 'The window opened by itself' }
  Start-Sleep -Seconds 5
  # No more writing in the folder of this recording.
  $folder = Get-ChildItem $recordings -Directory | Sort-Object CreationTime | Select-Object -Last 1
  & icacls $folder.FullName /deny "$($env:USERNAME):(OI)(CI)(W,DC,DE)" /T /C /Q | Out-Null
  Clear-Toasts
  Send-App '--stop-meeting'
  Expect-Toast 'an error while saving, with the window closed' 'problem med optagelsen' 90
  & icacls $folder.FullName /remove:d $env:USERNAME /T /C /Q | Out-Null

  # Nothing that names a folder, a device or a meeting leaves the app.
  $fixed = '^Tingskriver(Optagelsen er startet\. Husk at fort.lle de andre i m.det, at du optager\.|Optagelsen er stoppet\. M.det bliver gemt nu\.|Der er et problem med optagelsen\. .bn Tingskriver for at se mere\.)$'
  $other = @($script:Seen | Where-Object { $_ -notmatch $fixed })
  if ($other.Count) { Fail "Windows got other texts: $($other -join ' | ')" }
  Write-Host "ok  Windows only got the three fixed texts ($($script:Seen.Count) messages)"

  # A later launch shows the window of the running app.
  Start-Process $Exe
  $condition = New-Object System.Windows.Automation.PropertyCondition $AE::ProcessIdProperty, $script:App.Id
  $script:Window = Wait-For { $AE::RootElement.FindFirst($Tree::Children, $condition) } 30
  if (-not $script:Window) { Fail 'The window did not open again' }
  Start-Sleep -Seconds 1
  Save-Screen 'waiting-messages'
  if (-not (Wait-For { Test-Text 'Mikrofonen er v.k' } 5)) {
    Get-Elements | ForEach-Object { Write-Host "  $($_.Type) | $($_.Name)" }
    Fail 'The message about the microphone did not wait for the window'
  }
  Write-Host 'ok  the message about the microphone waited for the window'
  $meetings = @(Wait-For { Find-Button '^M.de \d' } 20)
  foreach ($button in $meetings) {
    $button.Element.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
    if (Wait-For { Test-Text '^Mikrofonen var v.k fra \d\d:\d\d til \d\d:\d\d\.' } 5) { $shown = $true; break }
  }
  Save-Screen 'meeting'
  if (-not $shown) {
    Get-Elements | ForEach-Object { Write-Host "  $($_.Type) | $($_.Name)" }
    Fail 'The page of the meeting does not say that the microphone was gone'
  }
  Write-Host 'ok  the page of the meeting says when the microphone was gone'
  if ($script:App.HasExited) { Fail 'The app ended' }
  if (Select-String -Path $log -Pattern 'panic' -Quiet) { Fail 'The log has a panic' }
  Write-Host 'ok  the app still runs, no panic in the log'
  Write-Host 'WINDOWS MESSAGES PASSED'
}
finally {
  Stop-App
  if (Test-Path $log) { Copy-Item $log $OutputDir }
}
