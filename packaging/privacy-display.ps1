# Operates only on the vendor device created by DeskStream's full installer.
[CmdletBinding()]
param([Parameter(Mandatory)][ValidateSet('InstallHost','RestoreHead','Remove')][string]$Action)
$ErrorActionPreference = 'Stop'
$receipt = 'HKLM:\SOFTWARE\DeskStream\PrivacyDisplay'
$app = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'DeskStream'
$service = Join-Path $app 'desk-service.exe'
$expectedZip = '629B51E9944762BAE73948171C65D09A79595CF4C771A82EBC003FBBA5B24F51'
$instancePattern = '^ROOT\\(DISPLAY|USBMMIDD)\\[0-9A-F]{4}$'
$taskName = 'DeskStream Privacy Display'
$shell = Join-Path ([Environment]::SystemDirectory) 'WindowsPowerShell\v1.0\powershell.exe'
$restoreArgs = '-NoLogo -NoProfile -NonInteractive -ExecutionPolicy RemoteSigned -File "' + (Join-Path $app 'privacy-display.ps1') + '" -Action RestoreHead'

function Get-OwnedTask {
    $task = Get-ScheduledTask -TaskName $taskName -TaskPath '\' -ErrorAction SilentlyContinue
    if ($task -and ($task.Actions.Count -ne 1 -or $task.Actions[0].Execute -ne $shell -or $task.Actions[0].Arguments -ne $restoreArgs)) {
        throw 'A separately managed scheduled task already uses the privacy display task name.'
    }
    $task
}
function Register-RestoreTask {
    if (Get-OwnedTask) { return }
    $user = (Get-CimInstance Win32_ComputerSystem).UserName
    if (!$user) { throw 'Sign in to the physical console before installing the display.' }
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $user
    $trigger.Delay = 'PT20S'
    $command = New-ScheduledTaskAction -Execute $shell -Argument $restoreArgs
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Minutes 2)
    Register-ScheduledTask -TaskName $taskName -User 'SYSTEM' -Trigger $trigger -Action $command -Settings $settings -RunLevel Highest -Description 'Restore the previously installed DeskStream virtual display when the owner signs in.' | Out-Null
}
function Test-PresentHead([string]$Adapter) {
    # Session 0 cannot query the interactive CCD desktop. Use present PnP monitor ancestry.
    $monitors = @(Get-CimInstance Win32_PnPEntity -Filter "ClassGuid='{4D36E96E-E325-11CE-BFC1-08002BE10318}'" |
        Where-Object { $_.Present -ne $false })
    foreach ($monitor in $monitors) {
        $id = $monitor.DeviceID
        for ($level=0; $id -and $level -lt 12; $level++) {
            if ($id -eq $Adapter) { return $true }
            if ($id -like 'HTREE\ROOT\*') { break }
            $id = (Get-PnpDeviceProperty -InstanceId $id -KeyName DEVPKEY_Device_Parent -ErrorAction Stop).Data
        }
    }
    return $false
}

function Get-VendorDevices {
    @(Get-CimInstance Win32_PnPEntity -Filter "ClassGuid='{4D36E968-E325-11CE-BFC1-08002BE10318}'" |
        Where-Object { $_.HardwareID -contains 'usbmmIdd' -and $_.DeviceID -match $instancePattern } |
        ForEach-Object { $_.DeviceID })
}
function Get-Outputs {
    $json = & $service --active-displays
    if ($LASTEXITCODE -ne 0 -or !$json) { throw 'Cannot inspect the interactive display configuration.' }
    @($json | ConvertFrom-Json | ForEach-Object { $_ })
}
function Test-Ready {
    & $service --has-privacy-display | Out-Null
    if ($LASTEXITCODE -notin 0,2) { throw 'Display topology could not be verified.' }
    return ($LASTEXITCODE -eq 0)
}
function Remove-OwnedDevice {
    if (!(Test-Path -LiteralPath $receipt)) { return }
    $owner = (Get-ItemProperty -LiteralPath $receipt).DeviceInstance
    if (!$owner -and !(Get-VendorDevices)) {
        Remove-Item -LiteralPath $receipt
        return
    }
    if (!$owner -or $owner -notmatch $instancePattern) { throw 'Unfinished privacy display registration.' }
    if (Get-OwnedTask) { Unregister-ScheduledTask -TaskName $taskName -TaskPath '\' -Confirm:$false }
    if (@(Get-VendorDevices) -contains $owner) {
        & $service --remove-builtin-display | Out-Null
        if ($LASTEXITCODE -notin 0,3010) { throw 'Windows could not remove the registered privacy display.' }
        $script:rebootRequired = $LASTEXITCODE -eq 3010
    }
    Remove-Item -LiteralPath $receipt -ErrorAction Stop
}
try {
    if (![Environment]::Is64BitProcess -or [IO.Path]::GetFullPath($PSCommandPath) -ne (Join-Path $app 'privacy-display.ps1')) {
        throw 'Run the installed 64-bit privacy display helper.'
    }
    $restore = $Action -eq 'RestoreHead'
    $owned = Get-ItemProperty -LiteralPath $receipt -ErrorAction SilentlyContinue
    if ($Action -eq 'Remove' -and !$owned) { exit 0 }
    $existing = @(Get-VendorDevices)
    if ($owned.PendingSince -and !$owned.DeviceInstance -and $existing.Count -eq 1) {
        $created = (Get-PnpDeviceProperty -InstanceId $existing[0] -KeyName DEVPKEY_Device_FirstInstallDate).Data
        $began = [DateTimeOffset]::Parse($owned.PendingSince)
        if (!$created -or ([DateTimeOffset]$created) -lt $began.AddSeconds(-1) -or ([DateTimeOffset]$created) -gt $began.AddMinutes(2)) {
            throw 'Cannot match the present device to the interrupted installation.'
        }
        New-ItemProperty -Path $receipt -Name DeviceInstance -Value $existing[0] -PropertyType String -Force | Out-Null
        $owned = Get-ItemProperty -LiteralPath $receipt
    }
    if ($Action -eq 'Remove') { Remove-OwnedDevice; if ($rebootRequired) { exit 3010 }; exit 0 }
    if ($restore) {
        if (!$owned.DeviceInstance -or $existing.Count -ne 1 -or $existing[0] -ne $owned.DeviceInstance) { exit 0 }
        if (Test-PresentHead $owned.DeviceInstance) { exit 0 }
    } elseif (Test-Ready) {
        if ($owned.DeviceInstance -and $existing -contains $owned.DeviceInstance) { Register-RestoreTask }
        exit 0
    } else { $before = @(Get-Outputs) }
    if ($existing.Count -and ($existing.Count -ne 1 -or !$owned -or $owned.DeviceInstance -ne $existing[0])) {
        throw 'An independent display driver is already installed. Its devices were retained.'
    }
    $bundle = Join-Path $app 'components\display\usbmmidd_v2.zip'
    if ((Get-FileHash -LiteralPath $bundle).Hash -ne $expectedZip) { throw 'Display package integrity check failed.' }
    # The original archive contains both architectures, the license and the signed INF catalog.
    $parent = Split-Path $bundle
    $staging = Join-Path $parent ('stage-' + [Guid]::NewGuid().ToString('N'))
    try {
        Expand-Archive -LiteralPath $bundle -DestinationPath $staging
        $driver = Join-Path $staging 'usbmmidd_v2'
        $tool = Join-Path $driver 'deviceinstaller64.exe'
        if ((Get-FileHash -LiteralPath $tool).Hash -ne 'E9BAA02CDAE921ACF0AAE4D8E8C29A4CDF4057AB61F9C60862B7CC439E2753F7' -or
            (Get-AuthenticodeSignature -LiteralPath (Join-Path $driver 'usbmmidd.cat')).Status -ne 'Valid') {
            throw 'The vendor tool or signed display catalog could not be verified.'
        }
        if ($restore) {
            if (!(Test-PresentHead $owned.DeviceInstance)) {
                & $tool enableidd 1 | Out-Null
                if ($LASTEXITCODE -ne 0) { throw 'Failed to restore the previously registered virtual monitor.' }
            }
            exit 0
        }
        if (!$existing.Count) {
            New-Item -Path $receipt -Force | Out-Null
            New-ItemProperty -Path $receipt -Name PendingSince -Value ([DateTimeOffset]::UtcNow.ToString('o')) -PropertyType String -Force | Out-Null
            & $tool install (Join-Path $driver 'usbmmIdd.inf') usbmmIdd | Out-Null
            $installedCode = $LASTEXITCODE
            $until = [DateTime]::UtcNow.AddSeconds(18)
            do {
                $devices = @(Get-VendorDevices)
                if ($devices.Count) { break }
                Start-Sleep -Milliseconds 400
            } while ([DateTime]::UtcNow -lt $until)
            if ($devices.Count -ne 1) { throw 'Windows did not identify exactly one newly created vendor adapter.' }
            New-Item -Path $receipt -Force | Out-Null
            New-ItemProperty -Path $receipt -Name DeviceInstance -Value $devices[0] -PropertyType String -Force | Out-Null
            if ($installedCode -notin 0,1,3010) { throw "Driver installation failed ($installedCode)." }
        }
        # Each enable call adds another head. A repair must never add to a mirrored or
        # otherwise unusable existing head; leave its configuration to Windows.
        & $service --has-builtin-display-target | Out-Null
        $headStatus = $LASTEXITCODE
        if ($headStatus -eq 2) {
            & $tool enableidd 1 | Out-Null
            if ($LASTEXITCODE -ne 0) { throw 'Windows could not enable a private virtual output.' }
        } elseif ($headStatus -ne 0) { throw 'Cannot identify the vendor display outputs.' }
        $until = [DateTime]::UtcNow.AddSeconds(12)
        do {
            if (Test-Ready) {
                $after = @(Get-Outputs)
                foreach ($old in $before) {
                    $same = @($after | Where-Object { $_.id -eq $old.id -and $_.primary -eq $old.primary -and
                        $_.x -eq $old.x -and $_.y -eq $old.y -and $_.width -eq $old.width -and $_.height -eq $old.height })
                    if (!$same.Count) { throw 'Windows changed an existing desktop output during driver installation.' }
                }
                Register-RestoreTask
                exit 0
            }
            Start-Sleep -Milliseconds 450
        } while ([DateTime]::UtcNow -lt $until)
        throw 'Windows did not activate an independent signed virtual output.'
    } catch {
        if (!$existing.Count -and (Get-ItemProperty -LiteralPath $receipt -ErrorAction SilentlyContinue).DeviceInstance) { Remove-OwnedDevice }
        throw
    } finally {
        if (Test-Path -LiteralPath $staging) {
            $target = (Resolve-Path -LiteralPath $staging).Path
            if ((Split-Path $target) -ne $parent -or (Split-Path $target -Leaf) -notmatch '^stage-[a-f0-9]{32}$') { throw 'Unexpected extraction path.' }
            Remove-Item -LiteralPath $target -Recurse -Force
        }
    }
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 21
}
