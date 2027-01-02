# Finds and presses the app's own buttons through UI Automation, as a screen reader does.
# Windows PowerShell 5.1, which has the client built in.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Windows.Forms, System.Drawing
$AE = [System.Windows.Automation.AutomationElement]
$Tree = [System.Windows.Automation.TreeScope]

function Fail([string] $text) {
  Save-Screen 'failed'
  throw "FAILED: $text"
}

function Save-Screen([string] $name) {
  $area = [System.Windows.Forms.SystemInformation]::VirtualScreen
  $image = New-Object System.Drawing.Bitmap $area.Width, $area.Height
  $graphics = [System.Drawing.Graphics]::FromImage($image)
  $graphics.CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
  $image.Save((Join-Path $OutputDir "$name.png"))
  $graphics.Dispose(); $image.Dispose()
}

function Wait-For([scriptblock] $find, [int] $seconds) {
  $deadline = (Get-Date).AddSeconds($seconds)
  do {
    $found = & $find
    if ($found) { return $found }
    Start-Sleep -Milliseconds 300
  } while ((Get-Date) -lt $deadline)
  return $null
}

function Start-App([string[]] $arguments) {
  $start = @{ FilePath = $Exe; PassThru = $true }
  if ($arguments) { $start.ArgumentList = $arguments }
  $script:App = Start-Process @start
  $null = $script:App.Handle
  $condition = New-Object System.Windows.Automation.PropertyCondition $AE::ProcessIdProperty, $script:App.Id
  $script:Window = Wait-For { $AE::RootElement.FindFirst($Tree::Children, $condition) } 60
  if (-not $script:Window) { Fail 'The window did not open' }
}

function Stop-App {
  if ($script:App -and -not $script:App.HasExited) {
    $script:App.Kill()
    [void]$script:App.WaitForExit(15000)
  }
}

# Every element with a name, as text and element.
function Get-Elements {
  $all = $script:Window.FindAll($Tree::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
  foreach ($element in $all) {
    try { $name = $element.Current.Name } catch { continue }
    if ($name) { [pscustomobject]@{ Name = $name; Element = $element; Type = $element.Current.ControlType.ProgrammaticName } }
  }
}

function Find-Button([string] $pattern) {
  return @(Get-Elements | Where-Object { $_.Type -eq 'ControlType.Button' -and $_.Name -match $pattern })
}

function Get-Button([string] $pattern, [int] $seconds = 20) {
  $found = Wait-For { Find-Button $pattern | Select-Object -First 1 } $seconds
  if (-not $found) {
    Write-Host 'The window has:'
    Get-Elements | ForEach-Object { Write-Host "  $($_.Type) | $($_.Name)" }
    Fail "No button $pattern"
  }
  return $found
}

Add-Type -Namespace Ui -Name Mouse -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
[DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint x, uint y, int data, UIntPtr extra);
'@

# The app answers a press by clicking where the button is, so it must be in view: turn the wheel over the page.
function Show-Button($button) {
  for ($turn = 0; $turn -lt 80; $turn++) {
    $at = $button.Element.Current.BoundingRectangle
    $middle = $at.Y + $at.Height / 2
    if ($at.Height -gt 0 -and $middle -gt 210 -and $middle -lt 690) { return $button }
    [void][Ui.Mouse]::SetCursorPos(600, 450)
    [Ui.Mouse]::mouse_event(0x0800, 0, 0, $(if ($middle -ge 690) { -120 } else { 120 }), [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 250
    $again = Find-Button ('^' + [regex]::Escape($button.Name) + '$') | Select-Object -First 1
    if ($again) { $button = $again }
  }
  Fail "$($button.Name) did not come into view"
}

function Push-Button($button) {
  $button = Show-Button $button
  Write-Host "press: $($button.Name)"
  $button.Element.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
  Start-Sleep -Milliseconds 700
}

function Test-Text([string] $pattern) {
  return @(Get-Elements | Where-Object { $_.Name -match $pattern }).Count -gt 0
}
