# Local diagnostic only. The isolated media workers receive no remote SDP, ICE server or inputs.
[CmdletBinding(DefaultParameterSetName='Guest')]
param(
    [Parameter(Mandatory,ParameterSetName='Guest')][string]$OutputDirectory,
    [Parameter(Mandatory,ParameterSetName='Library')][switch]$LibraryOnly
)
$ErrorActionPreference = 'Stop'

function Get-ErrorCategory([string]$Text) {
    if ($Text -match 'No H\.264 encoder produced an IDR|No usable H.264 capture path') { return 'no-capture-encoder' }
    if ($Text -match 'No video buffer|without producing a buffer') { return 'capture-no-buffer' }
    if ($Text -match 'no longer attached|No monitors|no display|monitor index') { return 'monitor-unavailable' }
    if ($Text -match 'Failed to create|no element|Could not create|not found|not available') { return 'missing-component' }
    if ($Text -match 'not.negotiated|could not link|failed to link|incompatible caps') { return 'caps-negotiation' }
    if ($Text -match 'denied|not permitted|access denied') { return 'access-denied' }
    if ($Text -match 'wasapi|audio device|audio client') { return 'audio-device' }
    if ($Text -match 'Direct3D|DXGI|D3D11') { return 'graphics-device' }
    return 'unclassified'
}

function Read-MediaLine($Result, [string]$Stream, [string]$Line, [long]$AtMs) {
    if ($Stream -eq 'stderr') {
        $Result.stderr_lines++
        if ($Line -match '^(h264_nvenc|h264_qsv|h264_amf|libopenh264):') {
            $Result.encoder_probe_failures[$Matches[1]] = Get-ErrorCategory $Line
        }
        return
    }
    try { $event = ConvertFrom-Json -InputObject $Line -ErrorAction Stop } catch { $Result.invalid_lines++; return }
    switch ($event.type) {
        'ready' {
            $Result.ready = $true
            if ($null -eq $Result.ready_ms) { $Result.ready_ms = $AtMs }
            if ($event.encoder -in @('h264_nvenc','h264_qsv','h264_amf','libopenh264','nvd3d11h264enc','qsvh264enc','amfh264enc','mfh264enc','x264enc')) { $Result.encoder = $event.encoder }
            if ($event.capture_source -in @('dxgi','gdi','d3d11screencapturesrc','gdiscreencapsrc')) { $Result.capture_source = $event.capture_source }
        }
        'sdp' {
            if ($event.kind -eq 'offer' -and $event.sdp -match '(?m)^v=0\s*$') {
                $Result.offers++
                if ($null -eq $Result.offer_ms) { $Result.offer_ms = $AtMs }
            }
        }
        'ice' {
            $kind = 'other'
            if ($null -eq $Result.first_ice_ms) { $Result.first_ice_ms = $AtMs }
            if ($event.candidate -match '(?:^|\s)typ\s+(host|srflx|prflx|relay)(?:\s|$)') { $kind = $Matches[1].ToLowerInvariant() }
            $Result.ice[$kind]++
        }
        'audio_state' { if ($event.state -in @('playing','reconnecting')) { $Result.audio_states[$event.state]++ } }
        'error' { $category = Get-ErrorCategory ([string]$event.message); $Result.errors[$category] = 1 + [int]$Result.errors[$category] }
    }
}

function Test-MediaStartup([string]$App, [bool]$Software, [string]$Device,
        [int]$TimeoutMs=34000, [string]$Profile, [switch]$Synthetic) {
    $r = [ordered]@{ forced_software=$Software; ready=$false; ready_ms=$null; offer_ms=$null; first_ice_ms=$null; encoder=$null; capture_source=$null; offers=0
        ice=@{host=0;srflx=0;prflx=0;relay=0;other=0}; audio_states=@{playing=0;reconnecting=0}
        errors=@{}; encoder_probe_failures=@{}; stderr_lines=0; invalid_lines=0; stop_reason='worker-exited'; exit_code=$null; elapsed_ms=0 }
    $start = [Diagnostics.ProcessStartInfo]::new((Join-Path $App 'desk-media.exe'), 'host')
    $start.WorkingDirectory = $App
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardInput = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $wireUtf8 = [Text.UTF8Encoding]::new($false)
    $start.StandardOutputEncoding = $wireUtf8
    $start.StandardErrorEncoding = $wireUtf8
    $process = [Diagnostics.Process]::new()
    $process.StartInfo = $start
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $started = $false
    try {
        $started = $process.Start()
        # Write UTF-8 to the pipe even on Windows PowerShell 5.1 / .NET Framework.
        $writer = [IO.StreamWriter]::new($process.StandardInput.BaseStream, $wireUtf8)
        $writer.AutoFlush = $true
        $readers = @{stdout=$process.StandardOutput; stderr=$process.StandardError}
        $reads = @{stdout=$readers.stdout.ReadLineAsync(); stderr=$readers.stderr.ReadLineAsync()}
        if (!$Profile) { $Profile=if ($Software) { 'low' } else { 'balanced' } }
        $init = @{type='init';profile=$Profile;force_software=$Software;test_source=$Synthetic.IsPresent;headless=$false;ice_servers=@()}
        if ($Device) { $init.device=$Device }
        $writer.WriteLine(($init | ConvertTo-Json -Compress))
        $readyAt = $null
        while ($reads.Count -gt 0 -and $clock.ElapsedMilliseconds -lt $TimeoutMs) {
            foreach ($key in @('stdout','stderr')) {
                # Drain both streams fairly, even if one source logs continuously.
                for ($i = 0; $i -lt 40 -and $reads.ContainsKey($key) -and $reads[$key].IsCompleted; $i++) {
                    $line = $reads[$key].GetAwaiter().GetResult()
                    if ($null -eq $line) { $reads.Remove($key); break }
                    Read-MediaLine $r $key $line $clock.ElapsedMilliseconds
                    $reads[$key] = $readers[$key].ReadLineAsync()
                }
            }
            if ($r.ready -and $r.offers -gt 0) {
                if ($null -eq $readyAt) { $readyAt = $clock.ElapsedMilliseconds }
                # Give local trickle ICE a brief observation window after the offer.
                if ($clock.ElapsedMilliseconds - $readyAt -gt 850) { $r.stop_reason='ready-and-offer'; break }
            }
            if ($reads.Count) { Start-Sleep -Milliseconds 20 }
        }
        if ($clock.ElapsedMilliseconds -ge $TimeoutMs) { $r.stop_reason='deadline' }
    } catch {
        $r.stop_reason = 'worker-io-error'
        $r.errors[(Get-ErrorCategory $_.Exception.Message)] = 1
    } finally {
        if ($started) {
            if (!$process.HasExited) {
                try { $writer.WriteLine('{"type":"close"}'); $writer.Close() } catch {}
                if (!$process.WaitForExit(550)) {
                    try { $process.Kill() } catch { if (!$process.HasExited) { throw } }
                    $null = $process.WaitForExit(350)
                }
            }
            if ($process.HasExited) { $r.exit_code = $process.ExitCode }
        }
        $r.elapsed_ms = $clock.ElapsedMilliseconds
        $process.Dispose()
    }
    return $r
}

function Read-GuiEvidence([string]$Dir) {
    foreach ($file in (Get-ChildItem -LiteralPath $Dir -Filter 'Guest-*.jsonl' -File -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -match '^Guest-\d{8}-\d{6}-[a-f0-9]{8}\.jsonl$' -and !($_.Attributes -band [IO.FileAttributes]::ReparsePoint) } |
            Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 3)) {
        $rows = @()
        $skipped = 0
        foreach ($line in (Get-Content -LiteralPath $file.FullName -Tail 120 -Encoding UTF8)) {
            try { $source = ConvertFrom-Json -InputObject $line } catch { $skipped++; continue }
            if ($source.entry -ne 'gui' -or $source.format -ne 1 -or $source.host -isnot [bool] -or !$source.host) { $skipped++; continue }
            $row = [ordered]@{format=1;entry='gui';host=$true}
            foreach ($key in @('session','device','peer')) {
                $id = [guid]::Empty
                if ([guid]::TryParse([string]$source.$key,[ref]$id)) { $row[$key]=$id.ToString() }
            }
            foreach ($key in @('at_ms','frames','decoded_frames','audio_buffers','non_silent_audio_buffers','width','height',
                    'source_width','source_height','capture_fps','fps','rtt_ms','kbps','packets_received','packets_lost')) {
                $n=$source.$key
                if ($n -is [int] -or $n -is [long] -or $n -is [double] -or $n -is [decimal]) { $row[$key]=$n }
            }
            foreach ($key in @('secure','control_ready')) { if ($source.$key -is [bool]) { $row[$key]=$source.$key } }
            if ($source.path -in @('lan','direct','relay','unknown','pending')) { $row.path=$source.path }
            if ($source.decoder -in @('d3d11va_h264','ffmpeg_h264','d3d11h264dec','avdec_h264','mfh264dec')) { $row.decoder=$source.decoder }
            $video=$source.host_video
            if ($null -ne $video -and $video.encoder -in @('h264_nvenc','h264_qsv','h264_amf','libopenh264','nvd3d11h264enc','qsvh264enc','amfh264enc','mfh264enc','x264enc') -and
                    $video.capture_source -in @('dxgi','gdi','d3d11screencapturesrc','gdiscreencapsrc') -and $video.compatibility -is [bool]) {
                $row.host_video=@{encoder=$video.encoder;capture_source=$video.capture_source;compatibility=$video.compatibility}
            }
            $rows += $row
        }
        [ordered]@{name=$file.Name;bytes=$file.Length;rows=$rows;skipped_rows=$skipped}
    }
}

# Library consumers run only the media worker and do not enter the Hyper-V workflow.
if ($LibraryOnly) { return }
if (![Environment]::Is64BitProcess -or [Diagnostics.Process]::GetCurrentProcess().SessionId -eq 0) { throw 'Use the signed-in guest desktop.' }
$vm = Get-CimInstance Win32_ComputerSystem
if ($vm.Manufacturer -ne 'Microsoft Corporation' -or $vm.Model -ne 'Virtual Machine') { throw 'This test requires the Hyper-V guest.' }
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Run as the ordinary signed-in guest user.' }
$app = Join-Path $env:ProgramFiles 'DeskStream'
$lab = Join-Path $env:ProgramFiles 'DeskStream-VM-Lab'
$identity = Get-Content -LiteralPath (Join-Path $lab 'stage\lab-config.json') -Raw | ConvertFrom-Json
$nic = @(Get-NetAdapter | Where-Object { ($_.MacAddress -replace '[:-]','') -eq $identity.mac })
if ($identity.mac -notmatch '^[a-f0-9]{12}$' -or $nic.Count -ne 1) { throw 'Unexpected guest lab adapter.' }
$dir = Get-Item -LiteralPath $OutputDirectory
if (!$dir.PSIsContainer -or $dir.FullName -notmatch '^[a-z]:\\' -or [IO.DriveInfo]::new($dir.Root.Name).VolumeLabel -cne 'DSTREAMTEST') {
    throw 'Select an existing directory on the writable DSTREAMTEST evidence disk.'
}
foreach ($file in @('desk-media.exe','avcodec-62.dll','avutil-60.dll','swscale-9.dll','libopenh264.dll','libvpl.dll')) {
    if (!(Test-Path -LiteralPath (Join-Path $app $file) -PathType Leaf)) { throw 'Installed media runtime missing.' }
}
Add-Type -AssemblyName System.Windows.Forms
$primary = [Windows.Forms.Screen]::PrimaryScreen
if (!$primary) { throw 'No active primary display.' }
$roles = @(Get-CimInstance Win32_Process -Filter "Name='desk-client.exe'" | Where-Object {
    $_.ExecutablePath -eq (Join-Path $app 'desk-client.exe') -and $_.SessionId -eq [Diagnostics.Process]::GetCurrentProcess().SessionId
} | ForEach-Object {
    if ($_.CommandLine -match '--background-host') { 'background-host' }
    elseif ($_.CommandLine -match '--viewer-only') { 'viewer-only' }
    elseif ($_.CommandLine -match '--session-report') { 'foreground-measured' }
    else { 'foreground-other' }
})
$activeRender = $null
$audio = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render'
if (Test-Path -LiteralPath $audio) {
    $activeRender = @(Get-ChildItem -LiteralPath $audio | Where-Object {
        ((Get-ItemProperty -LiteralPath $_.PSPath).DeviceState -band 1) -eq 1
    }).Count
}
$evidence = Join-Path $lab 'evidence'
$adapters = @(Get-CimInstance Win32_VideoController)
$passes = [ordered]@{}
foreach ($file in @('installer-acceptance.json','installed.json')) {
    $p=Join-Path $evidence $file
    $passes[$file] = (Test-Path -LiteralPath $p) -and ((Get-Content -Raw -LiteralPath $p | ConvertFrom-Json).result -eq 'passed')
}
$report = [ordered]@{
    format=1; kind='guest-local-media-diagnostic'; started_utc=[DateTime]::UtcNow.ToString('o'); guest_model=$vm.Model
    displays=@([Windows.Forms.Screen]::AllScreens | ForEach-Object { @{primary=$_.Primary;width=$_.Bounds.Width;height=$_.Bounds.Height} })
    graphics_adapter_count=$adapters.Count
    adapter_current_modes=@($adapters | ForEach-Object { @{width=$_.CurrentHorizontalResolution;height=$_.CurrentVerticalResolution;hz=$_.CurrentRefreshRate} })
    active_render_endpoints=$activeRender
    installed=$passes; client_roles=$roles; gui=@(Read-GuiEvidence (Join-Path $env:LOCALAPPDATA 'DeskStream-Lab\reports')); media=@()
}
foreach ($software in @($false,$true)) {
    Write-Host ("Testing real guest desktop. Software forced: " + $software)
    $report.media += Test-MediaStartup $app $software $primary.DeviceName
}
$report.finished_utc=[DateTime]::UtcNow.ToString('o')
$name='guest-diagnostic-' + [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss') + '-' + [guid]::NewGuid().ToString('N') + '.json'
$path=Join-Path $dir.FullName $name
try {
    [IO.File]::WriteAllText(($path+'.tmp'),($report | ConvertTo-Json -Depth 9),[Text.UTF8Encoding]::new($false))
    [IO.File]::Move(($path+'.tmp'),$path)
} finally { if ([IO.File]::Exists($path+'.tmp')) { [IO.File]::Delete($path+'.tmp') } }
Write-Output $path
foreach ($probe in $report.media) {
    $mode=if ($probe.forced_software) { 'software' } else { 'auto' }
    $iceCount=0
    foreach ($n in $probe.ice.Values) { $iceCount += $n }
    Write-Host ("{0}: {1}, ready={2} ({3} ms), offers={4} ({5} ms), ICE={6}, encoder={7}, total={8} ms" -f
        $mode,$probe.stop_reason,$probe.ready,$probe.ready_ms,$probe.offers,$probe.offer_ms,$iceCount,$probe.encoder,$probe.elapsed_ms)
}
if ($report.gui.Count) {
    $latest=$report.gui[0]
    Write-Host ("Latest guest GUI: {0}, {1} bytes, {2} sanitized rows retained." -f $latest.name,$latest.bytes,$latest.rows.Count)
    if ($latest.rows.Count) {
        $last=$latest.rows[-1]
        Write-Host ("Last GUI sample: path={0}, control_ready={1}, frames={2}, decoded={3}, audio buffers={4}." -f
            $last.path,$last.control_ready,$last.frames,$last.decoded_frames,$last.audio_buffers)
    }
} else { Write-Host 'No matching guest GUI report.' }
