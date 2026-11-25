# Runs in the signed-in test VM. The signed-in user owns the DPAPI profile and measured GUI.
[CmdletBinding()]
param([switch]$AdminPhase, [guid]$RunId = [guid]::Empty)
$ErrorActionPreference='Stop'
$version='0.1.2'
$pin='B7760D996EC5835A2AD45CBB8100E3C455E44C490D856652B1A8106CEBDCE26E'
$name="DeskStream-$version-windows-x64.exe"
$app=Join-Path $env:ProgramFiles 'DeskStream'
$lab=Join-Path $env:ProgramFiles 'DeskStream-VM-Lab'
$client=Join-Path $app 'desk-client.exe'
$sessionId=[Diagnostics.Process]::GetCurrentProcess().SessionId
$reg='HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\DeskStream.Windows.x64_is1'
$results=Join-Path $PSScriptRoot 'results'
$utf8=[Text.UTF8Encoding]::new($false)

function Save-Json([string]$Path,$Record) {
    $tmp=$Path+'.'+[guid]::NewGuid().ToString('N')+'.tmp'
    try {
        [IO.File]::WriteAllText($tmp,($Record | ConvertTo-Json -Depth 6),$utf8)
        if ([IO.File]::Exists($Path)) { [IO.File]::Replace($tmp,$Path,[Management.Automation.Language.NullString]::Value) }
        else { [IO.File]::Move($tmp,$Path) }
    } finally { if ([IO.File]::Exists($tmp)) { [IO.File]::Delete($tmp) } }
}

function Assert-Guest {
    if (![Environment]::Is64BitProcess -or !$sessionId) { throw 'Use the interactive x64 Windows guest.' }
    $root=[IO.Path]::GetPathRoot($PSScriptRoot)
    if ($PSScriptRoot.TrimEnd('\') -ine $root.TrimEnd('\') -or [IO.DriveInfo]::new($root).VolumeLabel -cne 'DSTREAMTEST') {
        throw 'Open Start-GuestRetest.cmd in the root of DSTREAMTEST.'
    }
    $machine=Get-CimInstance Win32_ComputerSystem
    if ($machine.Manufacturer -ne 'Microsoft Corporation' -or $machine.Model -ne 'Virtual Machine') { throw 'Unexpected guest platform.' }
    $cfg=Get-Content -Raw -LiteralPath (Join-Path $lab 'stage\lab-config.json') | ConvertFrom-Json
    $nic=@(Get-NetAdapter | Where-Object { ($_.MacAddress -replace '[:-]','') -eq $cfg.mac })
    if ($cfg.mac -notmatch '^[a-f0-9]{12}$' -or $nic.Count -ne 1) { throw 'Unexpected guest lab adapter.' }
    $p=[Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
    if ($p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) -ne [bool]$AdminPhase) {
        throw 'Start the launcher as the ordinary signed-in user. Approve its installer child when prompted.'
    }
}

function Assert-Idle {
    $media=Join-Path $app 'desk-media.exe'
    if (Get-CimInstance Win32_Process -Filter "Name='desk-media.exe'" | Where-Object { !$_.ExecutablePath -or $_.ExecutablePath -eq $media }) {
        throw 'An installed or unidentified media worker is active. End that test session before retrying.'
    }
}

function Get-OwnedService {
    $service=Get-CimInstance Win32_Service -Filter "Name='DeskStreamHost'"
    if (!$service -or $service.PathName -ine ('"'+(Join-Path $app 'desk-service.exe')+'"') -or
        $service.StartName -notin @('LocalSystem','NT AUTHORITY\SYSTEM') -or $service.StartMode -ne 'Auto') {
        throw 'Expected the installed automatic DeskStreamHost service in Program Files.'
    }
    Get-Service -Name DeskStreamHost
}

function Set-OwnedService([bool]$Running) {
    $service=Get-OwnedService
    $target=if($Running) { 'Running' } else { 'Stopped' }
    if ($service.Status -ne $target) {
        if ($Running) { $service.Start() } else { $service.Stop() }
        $service.WaitForStatus($target,[TimeSpan]::FromSeconds(20))
    }
}

function Close-GuestGui {
    $deadline=[DateTime]::UtcNow.AddSeconds(15)
    $sent=@{}
    do {
        $owned=@(Get-CimInstance Win32_Process -Filter "Name='desk-client.exe' AND SessionId=$sessionId" | Where-Object { $_.ExecutablePath -eq $client })
        if (!$owned) { return }
        foreach($item in $owned) {
            if ($item.CommandLine -match '--background-host' -or $sent.ContainsKey($item.ProcessId)) { continue }
            $gui=Get-Process -Id $item.ProcessId -ErrorAction SilentlyContinue
            if ($gui -and $gui.MainWindowHandle -ne 0 -and $gui.CloseMainWindow()) { $sent[$item.ProcessId]=$true }
        }
        Start-Sleep -Milliseconds 200
    } while ([DateTime]::UtcNow -lt $deadline)
    throw 'The old DeskStream client did not close normally. All processes were preserved. Close it on the guest and retry.'
}

function Test-CurrentVersion {
    if ((Get-ItemProperty -LiteralPath $reg -ErrorAction SilentlyContinue).DisplayVersion -ne $version) { return $false }
    foreach ($file in @('desk-client.exe','desk-media.exe','desk-service.exe','unins000.exe','gstreamer\bin\gstreamer-1.0-0.dll')) {
        if (!(Test-Path -LiteralPath (Join-Path $app $file) -PathType Leaf)) { return $false }
    }
    $null=Get-OwnedService
    $v=(& $client --version | Out-String).Trim()
    return ($LASTEXITCODE -eq 0 -and $v -ceq ('desk-client '+$version))
}

function Invoke-Admin {
    $ready=[Threading.EventWaitHandle]::OpenExisting($eventName+'-ready')
    $ack=$null
    $restore=$false
    $protectedCopy=$null
    $record=[ordered]@{run_id=$RunId.ToString();status='failed';verified_version=$null;installed_now=$false;service_restored=$false;error=$null}
    try {
        $ack=[Threading.EventWaitHandle]::OpenExisting($eventName+'-ack')
        Assert-Idle
        $setup=Join-Path $PSScriptRoot $name
        $digest=((Get-Content -LiteralPath ($setup+'.sha256') -Raw).Trim() -split '\s+')
        if ($digest.Count -ne 2 -or $digest[0] -ine $pin -or $digest[1] -ine $name -or (Get-FileHash -LiteralPath $setup).Hash -ine $pin) {
            throw 'The installer or its checksum differs from the pinned release.'
        }
        $needsInstall=!(Test-CurrentVersion)
        $null=Get-OwnedService
        $restore=$true
        Set-OwnedService $false
        Close-GuestGui
        Assert-Idle
        if ($needsInstall) {
            $protectedCopy=Join-Path $lab ('evidence\retest-'+$RunId.ToString('N')+'.exe')
            [IO.File]::Copy($setup,$protectedCopy,$false)
            if ((Get-FileHash -LiteralPath $protectedCopy).Hash -ine $pin) { throw 'Protected installer copy differs.' }
            $process=Start-Process -FilePath $protectedCopy -ArgumentList @('/VERYSILENT','/SUPPRESSMSGBOXES','/SP-','/NORESTART','/NOCLOSEAPPLICATIONS','/TASKS=host') -Wait -PassThru
            if ($process.ExitCode -ne 0) { throw "Installer exit $($process.ExitCode)." }
            $record.installed_now=$true
            if (!(Test-CurrentVersion)) { throw 'The installed application did not pass the 0.1.2 checks.' }
            Set-OwnedService $false
            Close-GuestGui
        }
        $record.verified_version=$version
        $null=$ready.Set()
        if (!$ack.WaitOne([TimeSpan]::FromSeconds(70))) { throw 'Timed out waiting for ordinary-user measurement setup.' }
        $record.status='complete'
    } catch { $record.error=$_.Exception.Message; throw }
    finally {
        try {
            if ($restore) { Set-OwnedService $true; $record.service_restored=$true }
        } catch { $record.status='failed'; $record.error=($record.error+' '+$_.Exception.Message).Trim(); throw }
        finally {
            if ($ack) { $ack.Dispose() }; $ready.Dispose()
            if ($protectedCopy -and [IO.File]::Exists($protectedCopy)) { [IO.File]::Delete($protectedCopy) }
            Save-Json $adminRecord $record
        }
    }
}

function Set-RetestOptions {
    $info=[Diagnostics.ProcessStartInfo]::new($client,'--console')
    $info.UseShellExecute=$false; $info.CreateNoWindow=$true
    $info.RedirectStandardInput=$true; $info.RedirectStandardOutput=$true; $info.RedirectStandardError=$true
    $wireUtf8=[Text.UTF8Encoding]::new($false)
    $info.StandardOutputEncoding=$wireUtf8; $info.StandardErrorEncoding=$wireUtf8
    $proc=[Diagnostics.Process]::Start($info)
    # .NET Framework 4.x lacks ProcessStartInfo.StandardInputEncoding.
    $writer=[IO.StreamWriter]::new($proc.StandardInput.BaseStream,$wireUtf8)
    $writer.AutoFlush=$true
    $discard=$proc.StandardError.ReadToEndAsync()
    try {
        $deadline=[DateTime]::UtcNow.AddSeconds(12)
        $written=$false
        do {
            $writer.WriteLine('{"cmd":"inspect"}')
            $read=$proc.StandardOutput.ReadLineAsync()
            if (!$read.Wait(1600) -or !$read.Result) { throw 'Console did not return the default profile.' }
            # ConvertFrom-Json includes its input in some errors. Views contain account data.
            try { $event=ConvertFrom-Json -InputObject $read.Result -ErrorAction Stop }
            catch { throw 'The installed console returned invalid JSON.' }
            if ($event.type -eq 'view' -and $event.view.signed) {
                $view=$event.view
                if (!$view.allow -or $view.viewer_only -or $view.session) { throw 'Expected the enrolled, idle guest with hosting enabled.' }
                if ($view.force_software -and $view.relay) { return }
                if (!$written) {
                    $writer.WriteLine('{"cmd":"software_video","enabled":true}')
                    $writer.WriteLine('{"cmd":"relay","enabled":true}')
                    $written=$true
                }
            }
            Start-Sleep -Milliseconds 150
        } while ([DateTime]::UtcNow -lt $deadline)
        throw 'Enrolled profile or saved software/relay settings could not be verified.'
    } finally {
        try {
            if (!$proc.HasExited) { $writer.WriteLine('{"cmd":"quit"}'); $writer.Close() }
            if (!$proc.WaitForExit(4000)) { throw 'The temporary console did not exit. Close it before retrying.' }
            if ($proc.ExitCode -ne 0) { throw "The temporary console returned exit $($proc.ExitCode)." }
        } finally { $proc.Dispose() }
    }
}

try {
    Assert-Guest
    if (!$AdminPhase) { $RunId=[guid]::NewGuid() }
    if (!$RunId -or $RunId -eq [guid]::Empty) { throw 'Missing run ID.' }
    $eventName='Local\DeskStream-GuestRetest-'+$RunId.ToString('N')
    $adminRecord=Join-Path $lab ('evidence\retest-'+$RunId.ToString('N')+'.json')
    if ($AdminPhase) { Invoke-Admin; exit 0 }
    Assert-Idle
    Write-Host 'Collecting guest startup diagnostics before changing DeskStream...'
    $diagnostic=& (Join-Path $PSScriptRoot 'Collect-GuestDiagnostics.ps1') -OutputDirectory $results
    $ready=[Threading.EventWaitHandle]::new($false,'ManualReset',$eventName+'-ready')
    $ack=[Threading.EventWaitHandle]::new($false,'ManualReset',$eventName+'-ack')
    $child=$null
    $record=[ordered]@{run_id=$RunId.ToString();status='failed';diagnostic=[IO.Path]::GetFileName([string]$diagnostic); error=$null;options_verified=$false;measurement_report=$null;admin=$null}
    try {
        Write-Host 'Approve one guest administrator prompt for the installed host service and update.'
        $argsList='-NoProfile -ExecutionPolicy Bypass -File "'+$PSCommandPath+'" -AdminPhase -RunId '+$RunId.ToString()
        $child=Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -ArgumentList $argsList -Verb RunAs -PassThru
        $limit=[DateTime]::UtcNow.AddMinutes(7)
        while (!$ready.WaitOne(250)) {
            if ($child.HasExited) { throw "Installer phase exited $($child.ExitCode) before measurement setup." }
            if ([DateTime]::UtcNow -gt $limit) { throw 'Installer phase exceeded seven minutes.' }
        }
        Set-RetestOptions
        $record.options_verified=$true
        $measured=& (Join-Path $lab 'stage\Start-GuiMeasurement.ps1') -Role Guest
        $record.measurement_report=[IO.Path]::GetFileName($measured.Report)
        $null=$ack.Set()
        if (!$child.WaitForExit(35000) -or $child.ExitCode -ne 0) { throw 'Could not verify service restoration.' }
        $record.status='complete'
    } catch { $record.error=$_.Exception.Message; throw }
    finally {
        $null=$ack.Set()
        if ($child -and !$child.HasExited) { $null=$child.WaitForExit(25000) }
        if (Test-Path -LiteralPath $adminRecord) {
            $record.admin=Get-Content -LiteralPath $adminRecord -Raw | ConvertFrom-Json
            if ($record.admin.error) { Write-Host $record.admin.error -ForegroundColor Red }
        }
        if ($child) { $child.Dispose() }; $ack.Dispose(); $ready.Dispose()
        Save-Json (Join-Path $results 'guest-test.json') $record
    }
    Write-Host "Guest measured GUI is running: $($record.measurement_report)"
    $page=Join-Path $PSScriptRoot 'DeskStream-Guest-Probe.html'
    if (Test-Path -LiteralPath $page -PathType Leaf) {
        # Open a local copy so the report disk can subsequently be taken offline.
        $copy=Join-Path $env:LOCALAPPDATA 'DeskStream-Lab\DeskStream-Guest-Probe.html'
        Copy-Item -LiteralPath $page -Destination $copy -Force
        Start-Process -FilePath $copy
    }
} catch { Write-Host $_.Exception.Message -ForegroundColor Red; exit 1 }
