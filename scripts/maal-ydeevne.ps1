<#
.SYNOPSIS
  Måler ydeevne for den installerede Tingskriver-app (koldstart, varmstart, hukommelse, dikteringstid).

.DESCRIPTION
  Scriptet starter appen på en prøvemappe med opdigtede data (-DataMappe) og stopper kun den
  proces, det selv har startet, med dens underprocesser. Det læser logfiler og en kopi af
  dikteringshistorikken. Der printes kun tal, aldrig tekstindhold.

  Appen opretter og ændrer selv filer i prøvemappen, skriver i den fælles log og gør ved hver
  start ufærdige optagelser i musikmappen færdige, uanset datamappe. Derfor nægter scriptet at
  starte den, når der ligger en ufærdig optagelse.

  Kør:  powershell -ExecutionPolicy Bypass -File scripts\maal-ydeevne.ps1 -DataMappe C:\prøve
  Brug ikke pc'en imens (ca. 7 min): vinduet åbner fem gange. Se docs/ydeevne.md.

  Exitkoder: 1 forkert brug, 2 optagelse i gang eller ufærdig, 3 Tingskriver kører allerede,
  4 appen startede ikke eller gik ned, 5 ingen app at måle på.

.PARAMETER Repetitioner
  Antal gentagelser pr. måling. Medianen bruges. Standard 5.

.PARAMETER EfterMinutter
  Mål hukommelsen igen N minutter efter første tomgangsmåling (fx i tray). 0 = spring over.

.PARAMETER Dikteringer
  Antal seneste dikteringer der indgår i p50/p95. Standard 50.

.PARAMETER ExeSti
  Sti til appen. Standard er den nye app (GPUI),
  %LOCALAPPDATA%\TingskriverApp\current\tingskriver-app.exe. Filnavnet bestemmer også, hvilken
  proces og hvilken logfil der læses. Den gamle app (tingskriver.exe) har ingen prøvemappe og
  kan kun måles med -KunDiktering og -KunHukommelse.

.PARAMETER DataMappe
  Prøvemappen, appen startes på. Skal angives, når scriptet starter appen. Den skal være tom
  eller allerede brugt som prøvemappe (filen kun-opdigtede-data.txt). Aldrig din egen datamappe
  og aldrig en kopi af den: appen kan sende afleveringer, der venter i kopien. Dikteringerne
  læses også dér, og loggen læses ikke, for den er fælles for alle datamapper.

.PARAMETER TomgangSekunder
  Ventetid fra første synlige vindue til hukommelsesmåling. Standard 60.

.PARAMETER KunDiktering
  Mål kun dikteringstid (starter ikke appen).

.PARAMETER KunKoldstart
  Mål én koldstart og afslut. Kør efter en genstart af pc'en; brug -KoldLog for at samle
  flere kørsler (én tekstlinje pr. kørsel) og få medianen. Kræver -DataMappe.

.PARAMETER KunHukommelse
  Mål hukommelse og CPU på en allerede kørende app (fx lige efter et møde) og afslut.
  Starter, lukker og rører ikke appen.

.PARAMETER KoldLog
  Valgfri sti til en tekstfil som -KunKoldstart tilføjer sin måling til.
#>
param(
    [int]$Repetitioner = 5,
    [int]$EfterMinutter = 0,
    [int]$Dikteringer = 50,
    [string]$ExeSti = (Join-Path $env:LOCALAPPDATA 'TingskriverApp\current\tingskriver-app.exe'),
    [string]$DataMappe,
    [int]$TomgangSekunder = 60,
    [switch]$KunDiktering,
    [switch]$KunKoldstart,
    [switch]$KunHukommelse,
    [string]$KoldLog
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8

$AppId = 'dk.mahoje.tingskriver'
# Den gamle app hedder tingskriver.exe, den nye tingskriver-app.exe; loggen hedder det samme.
$ProcessNavn = [IO.Path]::GetFileNameWithoutExtension($ExeSti)
$StarterAppen = -not ($KunDiktering -or $KunHukommelse)
$ProeveMaerke = 'kun-opdigtede-data.txt'
$VinduTimeoutMs = 60000
$LukTimeoutSek = 10

# ---------------------------------------------------------------- hjælpere

function Get-Median([double[]]$Values) {
    if ($null -eq $Values -or $Values.Count -eq 0) { return $null }
    $s = @($Values | Sort-Object)
    $n = $s.Count
    if ($n % 2 -eq 1) { return [double]$s[($n - 1) / 2] }
    return ([double]$s[$n / 2 - 1] + [double]$s[$n / 2]) / 2
}

# Nearest-rank percentil (p mellem 0 og 100).
function Get-Percentile([double[]]$Values, [double]$P) {
    if ($null -eq $Values -or $Values.Count -eq 0) { return $null }
    $s = @($Values | Sort-Object)
    $rank = [math]::Ceiling($P / 100 * $s.Count)
    if ($rank -lt 1) { $rank = 1 }
    return [double]$s[$rank - 1]
}

function Format-Num($v, [int]$Decimals = 0) {
    if ($null -eq $v) { return 'n/a' }
    return ([double]$v).ToString("N$Decimals", [System.Globalization.CultureInfo]::GetCultureInfo('da-DK'))
}

# Alle udgaver af Tingskriver, den gamle og den nye.
function Get-AppProcesses {
    return @(Get-Process -Name 'tingskriver', 'tingskriver-app', $ProcessNavn -ErrorAction SilentlyContinue |
        Sort-Object Id -Unique)
}

# ---------------------------------------------------------------- Win32

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class TsWin {
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr CreateFileW(string name, uint access, uint share, IntPtr sec, uint mode, uint flags, IntPtr template);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern uint GetFinalPathNameByHandleW(IntPtr handle, System.Text.StringBuilder path, uint size, uint flags);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr handle);

    // The folder's own path: without junctions, links, short names and drives made by subst.
    public static string FinalPath(string path) {
        IntPtr handle = CreateFileW(path, 0, 7, IntPtr.Zero, 3, 0x02000000, IntPtr.Zero);
        if (handle == new IntPtr(-1)) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
        try {
            var text = new System.Text.StringBuilder(32768);
            uint length = GetFinalPathNameByHandleW(handle, text, (uint)text.Capacity, 0);
            if (length == 0 || length >= text.Capacity) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
            return text.ToString();
        } finally { CloseHandle(handle); }
    }
}
'@

# ---------------------------------------------------------------- sikkerhedstjek

function Get-RecordingFolders {
    $folders = @()
    # Appen bruger Dokumenter, når der ikke er en musikmappe.
    foreach ($known in @('MyMusic', 'MyDocuments')) {
        $base = [Environment]::GetFolderPath($known)
        if ($base) { $folders += (Join-Path $base 'tingskriver-recordings') }
    }
    $folders += (Join-Path $env:USERPROFILE 'Music\tingskriver-recordings')
    # Brugerens valgte mappe (save_folder) står i appens store-fil; den læses kun, aldrig skrives.
    $prefs = Join-Path (Join-Path $env:APPDATA $AppId) 'recording_preferences.json'
    if (Test-Path -LiteralPath $prefs) {
        try {
            $j = Get-Content -LiteralPath $prefs -Raw -Encoding UTF8 | ConvertFrom-Json
            $custom = $j.preferences.save_folder
            if ($custom) { $folders += [string]$custom }
        } catch { Write-Warning 'Kunne ikke læse recording_preferences.json; tjekker kun standardmappen.' }
    }
    return @($folders | Select-Object -Unique | Where-Object { Test-Path -LiteralPath $_ })
}

# Stopper, hvis filer i optagelsesmappen er ændret de seneste 2 minutter.
function Assert-NoRecordingInProgress {
    $recent = Get-RecentRecordingFiles
    if ($recent -gt 0) {
        Write-Warning "Der ser ud til at foregå en optagelse: $recent fil(er) i optagelsesmappen er ændret de seneste 2 minutter."
        Write-Warning 'Vent til optagelsen er færdig og kør igen.'
        exit 2
    }
}

function Get-RecentRecordingFiles {
    $cutoff = (Get-Date).AddMinutes(-2)
    $count = 0
    foreach ($f in (Get-RecordingFolders)) {
        $count += @(Get-ChildItem -LiteralPath $f -Recurse -File -Force -ErrorAction SilentlyContinue |
            Where-Object { $_.LastWriteTime -gt $cutoff }).Count
    }
    return $count
}

function Assert-AppNotRunning {
    if ((Get-AppProcesses).Count -gt 0) {
        Write-Warning 'Tingskriver kører allerede. Scriptet rører ikke en kørende app (der kan være en optagelse i gang).'
        Write-Warning 'Luk appen selv (også fra tray) og kør igen.'
        exit 3
    }
}

# Appen gør ufærdige optagelser færdige, hver gang den starter, også på en prøvemappe: den skriver i
# mødets mappe og prøver højst tre gange. Det må en måling ikke bruge af.
function Assert-NoUnfinishedRecording {
    foreach ($f in (Get-RecordingFolders)) {
        $unfinished = @(Get-ChildItem -LiteralPath $f -Directory -Force |
            Where-Object { Test-Path -LiteralPath (Join-Path $_.FullName '.checkpoints') })
        if ($unfinished.Count -gt 0) {
            Write-Warning "Der ligger $($unfinished.Count) ufærdig(e) optagelse(r) i musikmappen. Appen ville ændre dem ved start."
            Write-Warning 'Scriptet stopper uden at have startet appen. Åbn Tingskriver, og gør optagelserne færdige først.'
            exit 2
        }
    }
}

# Den opløste sti til en prøvemappe, der må bruges. Stier sammenlignes, som Windows selv skriver dem,
# så en anden stavning, et kort navn, en junction eller et subst-drev ikke slipper igennem.
function Resolve-TestFolder([string]$Path) {
    if ([string]::IsNullOrWhiteSpace($Path)) { throw 'Angiv -DataMappe: en tom prøvemappe til appen.' }
    if (-not (Test-Path -LiteralPath $Path -PathType Container)) { throw 'Mappen i -DataMappe findes ikke.' }
    $final = [TsWin]::FinalPath((Resolve-Path -LiteralPath $Path).ProviderPath)
    if ($final -notmatch '^\\\\\?\\[A-Za-z]:\\') { throw '-DataMappe skal ligge på et lokalt drev.' }
    foreach ($known in @('ApplicationData', 'LocalApplicationData')) {
        $real = Join-Path ([Environment]::GetFolderPath($known)) $AppId
        if (-not (Test-Path -LiteralPath $real)) { continue }
        $a = $final.TrimEnd('\') + '\'
        $b = [TsWin]::FinalPath($real).TrimEnd('\') + '\'
        if ($a.StartsWith($b, [StringComparison]::OrdinalIgnoreCase) -or $b.StartsWith($a, [StringComparison]::OrdinalIgnoreCase)) {
            throw '-DataMappe må ikke være appens egen datamappe, ligge i den eller have den i sig.'
        }
    }
    $folder = $final.Substring(4)
    $marker = Join-Path $folder $ProeveMaerke
    if (-not (Test-Path -LiteralPath $marker)) {
        if (@(Get-ChildItem -LiteralPath $folder -Force | Select-Object -First 1).Count -gt 0) {
            throw "-DataMappe skal være tom eller have filen $ProeveMaerke. Brug aldrig en kopi af dine egne data."
        }
        [IO.File]::WriteAllText($marker, "Prøvemappe til scripts/maal-ydeevne.ps1. Kun opdigtede data.`r`n")
    }
    return $folder
}

# ---------------------------------------------------------------- start / luk

# Den proces, scriptet selv har startet, til den er stoppet igen.
$script:Startet = $null

# Starter appen og returnerer tiden i ms, til hovedvinduet er synligt. Kommer det ikke, stopper målingen.
function Start-AppTimed {
    Assert-NoRecordingInProgress
    Assert-NoUnfinishedRecording
    Assert-AppNotRunning
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $script:Startet = Start-Process -FilePath $ExeSti -PassThru
    $proc = $script:Startet
    # Uden et håndtag til processen kendes dens afslutning ikke sikkert bagefter.
    $null = $proc.Handle
    while ($sw.ElapsedMilliseconds -lt $VinduTimeoutMs) {
        $proc.Refresh()
        if ($proc.HasExited) { break }
        $h = $proc.MainWindowHandle
        if ($h -ne [IntPtr]::Zero -and [TsWin]::IsWindowVisible($h)) { return $sw.Elapsed.TotalMilliseconds }
        Start-Sleep -Milliseconds 10
    }
    Assert-AppAlive
    Write-Warning "Hovedvinduet blev ikke synligt inden for $($VinduTimeoutMs / 1000) s. Der er ikke målt noget."
    exit 4
}

function Assert-AppAlive {
    if ($script:Startet.HasExited) {
        Write-Warning 'Appen lukkede af sig selv eller gav pladsen til en anden Tingskriver. Der er ikke målt noget.'
        exit 4
    }
}

# Stopper kun den proces, scriptet har startet, og dens underprocesser (llama-helper, ffmpeg m.fl.).
# Appen skjuler sig i tray ved CloseMainWindow, så den ender normalt med at blive stoppet hårdt.
# Varmstart måles derfor efter et kill. Optages der, får appen lov at køre videre.
function Stop-StartedApp {
    $proc = $script:Startet
    if ($null -eq $proc) { return }
    $script:Startet = $null
    if ($proc.HasExited) { return }
    if ((Get-RecentRecordingFiles) -gt 0) {
        Write-Warning 'Der ser ud til at foregå en optagelse. Appen kører videre på prøvemappen; stop den selv.'
        exit 2
    }
    [void]$proc.CloseMainWindow()
    if (-not $proc.WaitForExit($LukTimeoutSek * 1000)) {
        Write-Host "  (appen lukkede ikke selv inden $LukTimeoutSek s - den skjuler sig i tray - og stoppes)"
        $children = @(Get-ProcessTreeIds @($proc.Id) | Where-Object { $_ -ne $proc.Id })
        if (-not $proc.HasExited) { $proc.Kill() }
        [void]$proc.WaitForExit(10000)
        if ($children.Count -gt 0) { Stop-Process -Id $children -Force -ErrorAction SilentlyContinue }
    }
    # Underprocesser lukker typisk med forælderen; giv dem et øjeblik.
    Start-Sleep -Seconds 2
}

# ---------------------------------------------------------------- hukommelse

# Procestræ: appen og alle efterkommere (msedgewebview2, llama-helper, ffmpeg osv.).
function Get-ProcessTreeIds([int[]]$RootIds) {
    $all = @(Get-CimInstance Win32_Process -Property ProcessId, ParentProcessId, CreationDate)
    # Windows genbruger numre: et barn er startet efter sin forælder.
    $started = @{}
    foreach ($p in $all) { $started[[int]$p.ProcessId] = $p.CreationDate }
    $ids = New-Object 'System.Collections.Generic.HashSet[int]'
    foreach ($r in $RootIds) { [void]$ids.Add($r) }
    $changed = $true
    while ($changed) {
        $changed = $false
        foreach ($p in $all) {
            if ($ids.Contains([int]$p.ParentProcessId) -and -not $ids.Contains([int]$p.ProcessId) -and
                $p.CreationDate -ge $started[[int]$p.ParentProcessId]) {
                [void]$ids.Add([int]$p.ProcessId)
                $changed = $true
            }
        }
    }
    return @($ids)
}

# Returnerer MB for working set og private bytes pr. gruppe, samt antal processer.
function Get-MemorySample {
    # Den startede app, eller med -KunHukommelse den, der allerede kører.
    $roots = if ($script:Startet) { @($script:Startet.Id) } else {
        @(Get-Process -Name $ProcessNavn -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
    }
    $res = @{
        AppWS = 0.0; AppPB = 0.0
        WebViewWS = 0.0; WebViewPB = 0.0; WebViewCount = 0
        AndreWS = 0.0; AndrePB = 0.0; AndreCount = 0
        TotalWS = 0.0; TotalPB = 0.0
        CpuSeconds = 0.0
    }
    if (@($roots).Count -eq 0) { return $res }
    foreach ($id in (Get-ProcessTreeIds $roots)) {
        $p = Get-Process -Id $id -ErrorAction SilentlyContinue
        if (-not $p) { continue }
        $ws = $p.WorkingSet64 / 1MB
        $pb = $p.PrivateMemorySize64 / 1MB
        $cpu = 0.0
        try { $cpu = $p.TotalProcessorTime.TotalSeconds } catch { }
        $res.CpuSeconds += $cpu
        $name = $p.ProcessName.ToLowerInvariant()
        if ($name -eq $ProcessNavn) {
            $res.AppWS += $ws; $res.AppPB += $pb
        } elseif ($name -eq 'msedgewebview2') {
            $res.WebViewWS += $ws; $res.WebViewPB += $pb; $res.WebViewCount++
        } else {
            $res.AndreWS += $ws; $res.AndrePB += $pb; $res.AndreCount++
        }
        $res.TotalWS += $ws; $res.TotalPB += $pb
    }
    return $res
}

# Tomgangsmåling: venter, og måler CPU over de sidste 10 s af ventetiden.
function Measure-Idle([int]$WaitSeconds) {
    $cpuWindow = [math]::Min(10, $WaitSeconds)
    if ($WaitSeconds -gt $cpuWindow) { Start-Sleep -Seconds ($WaitSeconds - $cpuWindow) }
    $before = Get-MemorySample
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    if ($cpuWindow -gt 0) { Start-Sleep -Seconds $cpuWindow }
    $after = Get-MemorySample
    if ($script:Startet) { Assert-AppAlive }
    $elapsed = [math]::Max($sw.Elapsed.TotalSeconds, 0.001)
    $cores = [Environment]::ProcessorCount
    $after.CpuPct = [math]::Max(0.0, ($after.CpuSeconds - $before.CpuSeconds) / $elapsed / $cores * 100)
    return $after
}

# ---------------------------------------------------------------- dikteringstid

function Get-LogLatencies([int]$Max) {
    if ($DataMappe) { return @() }
    $dir = Join-Path $env:LOCALAPPDATA "$AppId\logs"
    $files = @("$ProcessNavn.log.2", "$ProcessNavn.log.1", "$ProcessNavn.log") |
        ForEach-Object { Join-Path $dir $_ } | Where-Object { Test-Path -LiteralPath $_ }
    $re = [regex]'Dictation: (\d+) ms from release to text \(engine (\w+), (\d+) ms audio, \d+ chars, app .*, method (\w+)\)\s*$'
    $rows = New-Object System.Collections.Generic.List[object]
    foreach ($f in $files) {
        # FileShare.ReadWrite: appen skriver måske stadig til filen.
        $fs = New-Object System.IO.FileStream($f, 'Open', 'Read', 'ReadWrite')
        $sr = New-Object System.IO.StreamReader($fs, [System.Text.Encoding]::UTF8)
        try {
            while (-not $sr.EndOfStream) {
                $m = $re.Match($sr.ReadLine())
                if ($m.Success -and $m.Groups[4].Value -ne 'none') {
                    $rows.Add([pscustomobject]@{
                        LatencyMs = [double]$m.Groups[1].Value
                        AudioMs   = [double]$m.Groups[3].Value
                    })
                }
            }
        } finally { $sr.Dispose() }
    }
    if ($rows.Count -gt $Max) { return @($rows | Select-Object -Last $Max) }
    # @(...) om en List[object] fejler i PowerShell ("Argument types do not match").
    return $rows.ToArray()
}

# Kører en SELECT mod en kopi af dictation.sqlite. Returnerer @{ Status; Lines }.
function Invoke-DictationQuery([string]$Query) {
    $dbName = 'dictation.sqlite'
    $db = $null
    $mapper = if ($DataMappe) { @($DataMappe) } else { @($env:APPDATA, $env:LOCALAPPDATA | ForEach-Object { Join-Path $_ $AppId }) }
    foreach ($mappe in $mapper) {
        $cand = Join-Path $mappe $dbName
        if (Test-Path -LiteralPath $cand) { $db = $cand; break }
    }
    if (-not $db) { return @{ Status = "$dbName findes ikke"; Lines = @() } }
    $sqlite = Get-Command sqlite3.exe -ErrorAction SilentlyContinue
    if (-not $sqlite) { return @{ Status = 'sqlite3.exe ikke på PATH (springes over)'; Lines = @() } }
    # Arbejd på en kopi, så den levende database (WAL) aldrig røres.
    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("tingskriver-maal-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        foreach ($suffix in @('', '-wal', '-shm')) {
            $src = $db + $suffix
            if (Test-Path -LiteralPath $src) { Copy-Item -LiteralPath $src -Destination (Join-Path $tmp ($dbName + $suffix)) }
        }
        $prevEap = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try { $out = & $sqlite.Source -readonly -separator ',' (Join-Path $tmp $dbName) $Query 2>&1 }
        finally { $ErrorActionPreference = $prevEap }
        if ($LASTEXITCODE -ne 0) { return @{ Status = 'sqlite3 kunne ikke læse tabellen (ældre appversion?)'; Lines = @() } }
        return @{ Status = 'ok'; Lines = @($out | ForEach-Object { "$_" }) }
    } finally {
        Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Get-HistoryLatencies([int]$Max) {
    $res = Invoke-DictationQuery "SELECT latency_ms, audio_ms FROM dictation_history WHERE insert_method IS NOT NULL ORDER BY created_at DESC LIMIT $Max;"
    $rows = @()
    foreach ($line in $res.Lines) {
        $parts = $line.Split(',')
        if ($parts.Count -eq 2) {
            $rows += [pscustomobject]@{ LatencyMs = [double]$parts[0]; AudioMs = [double]$parts[1] }
        }
    }
    return @{ Status = $res.Status; Rows = $rows }
}

# Tider pr. trin fra tabellen dictation_timings (kun tal, aldrig tekst). De seneste $Max pr. udbyder.
function Get-StepTimings([int]$Max) {
    $cols = 'provider, start_ms, capture_ms, transcribe_ms, polish_ms, insert_ms, total_ms, audio_ms'
    $res = Invoke-DictationQuery "SELECT $cols FROM (SELECT *, ROW_NUMBER() OVER (PARTITION BY provider ORDER BY created_at DESC, id DESC) AS n FROM dictation_timings WHERE inserted = 1) WHERE n <= $Max ORDER BY created_at DESC, id DESC;"
    $rows = @()
    foreach ($line in $res.Lines) {
        $p = $line.Split(',')
        if ($p.Count -ne 8) { continue }
        $num = { param($s) if ($s -eq '') { $null } else { [double]$s } }
        $rows += [pscustomobject]@{
            Provider = $p[0]; StartMs = (& $num $p[1]); CaptureMs = (& $num $p[2]); TranscribeMs = (& $num $p[3])
            PolishMs = (& $num $p[4]); InsertMs = (& $num $p[5]); TotalMs = (& $num $p[6]); AudioMs = (& $num $p[7])
        }
    }
    $byProvider = [ordered]@{}
    foreach ($name in @($rows | ForEach-Object { $_.Provider } | Sort-Object -Unique)) {
        $byProvider[$name] = @($rows | Where-Object { $_.Provider -eq $name } | Select-Object -First $Max)
    }
    return @{ Status = $res.Status; Providers = $byProvider }
}

function Get-StepValues($Rows, [string]$Prop) {
    return [double[]]@($Rows | ForEach-Object { $_.$Prop } | Where-Object { $null -ne $_ })
}

function Summarize-Latency($Rows) {
    # En funktion, der returnerer en tom liste, giver $null, og det må ikke tælle som en måling på 0 ms.
    $Rows = @($Rows | Where-Object { $null -ne $_ -and $null -ne $_.LatencyMs })
    $lat = @($Rows | ForEach-Object { $_.LatencyMs })
    # "15 s tale": optagelser mellem 10 og 20 s.
    $mid = @($Rows | Where-Object { $_.AudioMs -ge 10000 -and $_.AudioMs -le 20000 } | ForEach-Object { $_.LatencyMs })
    return @{
        N = $lat.Count
        P50 = Get-Percentile $lat 50
        P95 = Get-Percentile $lat 95
        NMid = $mid.Count
        P50Mid = Get-Percentile $mid 50
        P95Mid = Get-Percentile $mid 95
    }
}

# ---------------------------------------------------------------- maskineinfo

function Get-WebView2Version {
    $keys = @(
        'HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}',
        'HKLM:\SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}',
        'HKCU:\SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
    )
    foreach ($k in $keys) {
        $v = (Get-ItemProperty -Path $k -Name pv -ErrorAction SilentlyContinue).pv
        if ($v) { return $v }
    }
    return 'ikke fundet'
}

function Get-MachineInfo {
    $cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
    $os = Get-CimInstance Win32_OperatingSystem
    $cs = Get-CimInstance Win32_ComputerSystem
    $ubr = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -ErrorAction SilentlyContinue).UBR
    $build = $os.BuildNumber
    if ($ubr) { $build = "$build.$ubr" }
    $appVer = 'ukendt'
    if (Test-Path -LiteralPath $ExeSti) { $appVer = (Get-Item -LiteralPath $ExeSti).VersionInfo.ProductVersion }
    return [ordered]@{
        Dato      = (Get-Date).ToString('yyyy-MM-dd HH:mm')
        CPU       = ($cpu.Name -replace '\s+', ' ').Trim()
        Kerner    = "$($cpu.NumberOfCores) kerner / $($cpu.NumberOfLogicalProcessors) tråde"
        RAM       = "$([math]::Round($cs.TotalPhysicalMemory / 1GB, 1)) GB"
        Windows   = "$($os.Caption) build $build"
        WebView2  = Get-WebView2Version
        Appversion = $appVer
    }
}

# ================================================================ kørsel

if ($Repetitioner -lt 1) { throw 'Repetitioner skal være mindst 1.' }
if ($StarterAppen -and $ProcessNavn -ne 'tingskriver-app') {
    throw 'Kun den nye app (tingskriver-app.exe) kan startes på en prøvemappe. Brug -KunDiktering eller -KunHukommelse.'
}
if ($StarterAppen -or $PSBoundParameters.ContainsKey('DataMappe')) { $DataMappe = Resolve-TestFolder $DataMappe }

if ($KunHukommelse) {
    if (@(Get-Process -Name $ProcessNavn -ErrorAction SilentlyContinue).Count -eq 0) { Write-Warning "$ProcessNavn.exe kører ikke."; exit 5 }
    $m = Measure-Idle 10
    Write-Output ''
    Write-Output '| Måling | Værdi | Enhed |'
    Write-Output '|---|---|---|'
    Write-Output ("| Working set, i alt | {0} | MB |" -f (Format-Num $m.TotalWS))
    Write-Output ("| Private bytes, i alt | {0} | MB |" -f (Format-Num $m.TotalPB))
    Write-Output ("| - {1}.exe, working set | {0} | MB |" -f (Format-Num $m.AppWS), $ProcessNavn)
    Write-Output ("| - msedgewebview2.exe, working set ({1} processer) | {0} | MB |" -f (Format-Num $m.WebViewWS), $m.WebViewCount)
    Write-Output ("| - øvrige underprocesser, working set ({1} processer) | {0} | MB |" -f (Format-Num $m.AndreWS), $m.AndreCount)
    Write-Output ("| CPU (10 s) | {0} | % |" -f (Format-Num $m.CpuPct 2))
    exit 0
}

if ($StarterAppen -and -not (Test-Path -LiteralPath $ExeSti)) { throw "Appen findes ikke: $ExeSti (brug -ExeSti)." }

$machine = Get-MachineInfo
$result = [ordered]@{}

if ($StarterAppen) {
    # Prøvemappen, og ingen opdatering midt i målingen. Kun til appen: de gamle værdier sættes tilbage til sidst.
    $miljoe = @{ TINGSKRIVER_DATA_DIR = $DataMappe; TINGSKRIVER_UPDATE_FEED = 'off' }
    $foer = @{}
    foreach ($navn in $miljoe.Keys) { $foer[$navn] = [Environment]::GetEnvironmentVariable($navn) }
    try {
        foreach ($navn in $miljoe.Keys) { Set-Item -Path "Env:$navn" -Value $miljoe[$navn] }
        if ($KunKoldstart) {
            Write-Host 'Måler én koldstart (kør lige efter en genstart af pc''en for et rigtigt koldt tal).'
            $ms = Start-AppTimed
            Stop-StartedApp
            Write-Host ("Koldstart: {0} ms" -f (Format-Num $ms))
            if ($KoldLog) {
                [IO.File]::AppendAllText($KoldLog, ([math]::Round($ms).ToString([Globalization.CultureInfo]::InvariantCulture) + "`r`n"))
                $all = @(Get-Content -LiteralPath $KoldLog | Where-Object { $_ -match '^\d+(\.\d+)?$' } |
                    ForEach-Object { [double]::Parse($_, [Globalization.CultureInfo]::InvariantCulture) })
                Write-Host ("Median over {0} kørsler i {1}: {2} ms" -f $all.Count, $KoldLog, (Format-Num (Get-Median $all)))
            }
            exit 0
        }
        $koldMs = @(); $varmMs = @()
        $idle = @(); $late = @()
        for ($i = 1; $i -le $Repetitioner; $i++) {
            Write-Host "Kørsel $i af ${Repetitioner}: starter appen..."
            $ms = Start-AppTimed
            if ($i -eq 1) { $koldMs += $ms } else { $varmMs += $ms }
            Write-Host "  tomgangsmåling om $TomgangSekunder s..."
            $idle += , (Measure-Idle $TomgangSekunder)
            if ($EfterMinutter -gt 0) {
                # CloseMainWindow skjuler hovedvinduet i tray, så målingen efter ventetiden er en tray-måling.
                [void]$script:Startet.CloseMainWindow()
                Write-Host "  vinduet skjult i tray; venter $EfterMinutter min før næste måling..."
                Start-Sleep -Seconds ($EfterMinutter * 60)
                $late += , (Measure-Idle 10)
            }
            Write-Host '  lukker appen...'
            Stop-StartedApp
            Write-Host '  pause 3 s'
            Start-Sleep -Seconds 3
        }
        $result.Kold = $koldMs
        $result.Varm = $varmMs
        $result.Idle = $idle
        $result.Late = $late
    } finally {
        # Også ved fejl og Ctrl+C.
        try { Stop-StartedApp } finally {
            foreach ($navn in $foer.Keys) {
                if ($null -eq $foer[$navn]) { Remove-Item -Path "Env:$navn" -ErrorAction SilentlyContinue }
                else { Set-Item -Path "Env:$navn" -Value $foer[$navn] }
            }
        }
    }
}

$logRows = @()
$histRes = @{ Status = 'sprunget over'; Rows = @() }
try { $logRows = @(Get-LogLatencies $Dikteringer) } catch { Write-Warning "Kunne ikke læse loggen: $($_.Exception.Message)" }
try { $histRes = Get-HistoryLatencies $Dikteringer } catch { Write-Warning "Kunne ikke læse historikken: $($_.Exception.Message)" }
$stepRes = @{ Status = 'sprunget over'; Providers = [ordered]@{} }
try { $stepRes = Get-StepTimings $Dikteringer } catch { Write-Warning "Kunne ikke læse dikteringstider: $($_.Exception.Message)" }
$logSum = Summarize-Latency $logRows
$histSum = Summarize-Latency $histRes.Rows

# ---------------------------------------------------------------- rapport

function Med($Samples, [string]$Key) {
    if (-not $Samples -or $Samples.Count -eq 0) { return $null }
    return Get-Median ([double[]]@($Samples | ForEach-Object { $_[$Key] }))
}

$sb = New-Object System.Text.StringBuilder
[void]$sb.AppendLine('## Maskine')
[void]$sb.AppendLine()
[void]$sb.AppendLine('| Felt | Værdi |')
[void]$sb.AppendLine('|---|---|')
foreach ($k in $machine.Keys) { [void]$sb.AppendLine("| $k | $($machine[$k]) |") }
[void]$sb.AppendLine()
[void]$sb.AppendLine("## Resultater (median af $Repetitioner kørsler)")
[void]$sb.AppendLine()
[void]$sb.AppendLine('| Måling | Median | Enhed | Note |')
[void]$sb.AppendLine('|---|---|---|---|')

$json = [ordered]@{ maskine = $machine; repetitioner = $Repetitioner; resultater = [ordered]@{} }

function Add-Row([string]$Name, $Value, [string]$Unit, [string]$Note, [string]$JsonKey, [int]$Dec = 0) {
    [void]$sb.AppendLine("| $Name | $(Format-Num $Value $Dec) | $Unit | $Note |")
    if ($JsonKey) {
        $v = $null
        if ($null -ne $Value) { $v = [math]::Round([double]$Value, [math]::Max($Dec, 1)) }
        $json.resultater[$JsonKey] = $v
    }
}

if (-not $KunDiktering) {
    Add-Row 'Koldstart (første start i kørslen)' (Get-Median ([double[]]$result.Kold)) 'ms' "n = $($result.Kold.Count), ikke en median; proces start til synligt hovedvindue; ægte kold kræver -KunKoldstart efter genstart" 'koldstart_ms'
    Add-Row 'Varmstart' (Get-Median ([double[]]$result.Varm)) 'ms' "efter lukning, $($result.Varm.Count) målinger" 'varmstart_ms'
    $i0 = $result.Idle
    Add-Row "Tomgang efter $TomgangSekunder s: working set, i alt" (Med $i0 'TotalWS') 'MB' 'app + alle underprocesser' 'tomgang_ws_total_mb'
    Add-Row "Tomgang efter $TomgangSekunder s: private bytes, i alt" (Med $i0 'TotalPB') 'MB' 'app + alle underprocesser' 'tomgang_pb_total_mb'
    Add-Row "- $ProcessNavn.exe: working set" (Med $i0 'AppWS') 'MB' '' 'tomgang_ws_app_mb'
    Add-Row "- $ProcessNavn.exe: private bytes" (Med $i0 'AppPB') 'MB' '' 'tomgang_pb_app_mb'
    Add-Row '- msedgewebview2.exe: working set' (Med $i0 'WebViewWS') 'MB' "antal processer (median): $(Format-Num (Med $i0 'WebViewCount'))" 'tomgang_ws_webview_mb'
    Add-Row '- msedgewebview2.exe: private bytes' (Med $i0 'WebViewPB') 'MB' '' 'tomgang_pb_webview_mb'
    Add-Row '- øvrige underprocesser: working set' (Med $i0 'AndreWS') 'MB' "llama-helper, ffmpeg m.fl.; antal (median): $(Format-Num (Med $i0 'AndreCount'))" 'tomgang_ws_andre_mb'
    Add-Row '- øvrige underprocesser: private bytes' (Med $i0 'AndrePB') 'MB' '' 'tomgang_pb_andre_mb'
    Add-Row 'Tomgang: CPU' (Med $i0 'CpuPct') '%' 'gennemsnit over 10 s, af hele maskinen' 'tomgang_cpu_pct' 2
    if ($EfterMinutter -gt 0) {
        $l0 = $result.Late
        Add-Row "Efter $EfterMinutter min: working set, i alt" (Med $l0 'TotalWS') 'MB' 'app + alle underprocesser' 'efter_ws_total_mb'
        Add-Row "Efter $EfterMinutter min: private bytes, i alt" (Med $l0 'TotalPB') 'MB' 'app + alle underprocesser' 'efter_pb_total_mb'
        Add-Row "Efter $EfterMinutter min: CPU" (Med $l0 'CpuPct') '%' 'gennemsnit over 10 s' 'efter_cpu_pct' 2
    }
}

Add-Row 'Diktering p50 (log)' $logSum.P50 'ms' "slip til indsat, $($logSum.N) seneste" 'diktering_log_p50_ms'
Add-Row 'Diktering p95 (log)' $logSum.P95 'ms' "slip til indsat, $($logSum.N) seneste" 'diktering_log_p95_ms'
Add-Row 'Diktering p50, 10-20 s tale (log)' $logSum.P50Mid 'ms' "n = $($logSum.NMid); budgetmål 1500 ms" 'diktering_log_p50_15s_ms'
Add-Row 'Diktering p95, 10-20 s tale (log)' $logSum.P95Mid 'ms' "n = $($logSum.NMid)" 'diktering_log_p95_15s_ms'
Add-Row 'Diktering p50 (historik)' $histSum.P50 'ms' "n = $($histSum.N); $($histRes.Status)" 'diktering_hist_p50_ms'
Add-Row 'Diktering p95 (historik)' $histSum.P95 'ms' "n = $($histSum.N)" 'diktering_hist_p95_ms'

# Tider pr. trin og udbyder (tabellen dictation_timings, appen fra versionen med #12).
if ($stepRes.Providers.Count -eq 0) {
    [void]$sb.AppendLine("| Diktering pr. trin | n/a | | $($stepRes.Status); ingen dikteringer i dictation_timings endnu |")
}
foreach ($prov in $stepRes.Providers.Keys) {
    $r = $stepRes.Providers[$prov]
    $n = $r.Count
    $total = Get-StepValues $r 'TotalMs'
    Add-Row "Diktering $prov p50 (trin)" (Get-Median $total) 'ms' "slip til indsat, n = $n; advarsel over 1500" "diktering_${prov}_p50_ms"
    Add-Row "Diktering $prov p95 (trin)" (Get-Percentile $total 95) 'ms' "n = $n" "diktering_${prov}_p95_ms"
    $mid = [double[]]@($r | Where-Object { $_.AudioMs -ge 10000 -and $_.AudioMs -le 20000 } | ForEach-Object { $_.TotalMs })
    Add-Row "Diktering $prov p50, 10-20 s tale (trin)" (Get-Median $mid) 'ms' "n = $($mid.Count)" "diktering_${prov}_p50_15s_ms"
    foreach ($step in @(
            @('StartMs', 'tastetryk til optagelse', 'start'),
            @('CaptureMs', 'slip til lyd klar', 'capture'),
            @('TranscribeMs', 'transskription', 'transcribe'),
            @('PolishMs', 'polering', 'polish'),
            @('InsertMs', 'indsættelse', 'insert'))) {
        $v = Get-StepValues $r $step[0]
        if ($v.Count -eq 0) { continue }
        Add-Row "- $prov $($step[1]) p50 / p95" (Get-Median $v) 'ms' "p95 $(Format-Num (Get-Percentile $v 95)) ms, n = $($v.Count)" "diktering_${prov}_$($step[2])_p50_ms"
    }
}

Write-Output ''
Write-Output $sb.ToString()
Write-Output '## Maskinlæsbart'
Write-Output ''
Write-Output '```json'
Write-Output ($json | ConvertTo-Json -Depth 5)
Write-Output '```'
Write-Output ''
Write-Output 'Ikke målt af scriptet: optagelse af to spor, hukommelse efter et 30 min møde og efter en time i tray (kræver at du selv optager eller venter; brug -EfterMinutter for tray).'
