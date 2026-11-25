# Elevated host PowerShell. Use an existing dedicated run directory and a separate prepared kit.
# Attach places the kit contents and installer at the guest drive root. The guest writes to results\.
# Before Collect, close all workloads on that disk and take that disk offline in guest Disk Management.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('Attach','Collect')][string]$Action,
    [Parameter(Mandatory)][guid]$VMId,
    [Parameter(Mandatory)][string]$WorkDirectory,
    [string]$KitDirectory,
    [string]$Installer,
    [ValidatePattern('^[a-fA-F0-9]{64}$')][string]$InstallerSha256,
    [switch]$GuestDiskOffline
)
$ErrorActionPreference = 'Stop'
$size = 1536MB
$installerName = 'DeskStream-0.1.2-windows-x64.exe'
$basicData = [guid]'ebd0a0a2-b9e5-4433-87c0-68b6b72699c7'
$label = 'DSTREAMTEST'

function Assert-RegularItem($item) {
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Unexpected link: $($item.FullName)" }
}
function Get-LocalDirectory([string]$name) {
    $dir = Get-Item -LiteralPath $name -Force
    if ($dir -isnot [IO.DirectoryInfo] -or !$dir.Parent -or $dir.FullName -notmatch '^[a-z]:\\') { throw 'Expected a local subdirectory.' }
    for ($p = $dir; $p; $p = $p.Parent) { Assert-RegularItem $p }
    return $dir
}
function Read-InstallerHash($side) {
    Assert-RegularItem $side
    $line = [IO.File]::ReadAllText($side.FullName).Trim()
    if ($line -notmatch ('^([0-9a-f]{64})\s+\*?' + [regex]::Escape($installerName) + '$')) { throw 'Invalid installer hash sidecar.' }
    return $Matches[1]
}
function Copy-Kit($dir, [string]$target) {
    foreach ($entry in $dir.GetFileSystemInfos()) {
        Assert-RegularItem $entry
        $to = Join-Path $target $entry.Name
        if ($target -eq $root -and $entry.Name -eq $installerName -and $entry -is [IO.FileInfo] -and
            (Get-FileHash -LiteralPath $entry.FullName).Hash -eq $InstallerSha256) { continue }
        if ($target -eq $root -and $entry.Name -eq ($installerName + '.sha256') -and $entry -is [IO.FileInfo] -and
            (Read-InstallerHash $entry) -eq $InstallerSha256) { continue }
        if (Test-Path -LiteralPath $to) { throw "Kit name collides with an existing disk entry: $($entry.Name)" }
        if ($entry -is [IO.DirectoryInfo]) {
            [IO.Directory]::CreateDirectory($to) | Out-Null
            Copy-Kit $entry $to
        } else {
            [IO.File]::Copy($entry.FullName, $to)
        }
    }
}
function Get-LabVM {
    $vm = Get-VM -Id $VMId
    if ($VMId -eq [guid]::Empty -or $vm.Id -ne $VMId -or $vm.Name -cne 'DeskStream-Win11-Test' -or
        $vm.Notes -cne 'DeskStream local Windows guest test lab (v1)' -or $vm.Generation -ne 2 -or $vm.State -ne 'Running') {
        throw 'Expected the running generation 2 DeskStream lab VM with the supplied ID.'
    }
    return $vm
}
function Get-TestVhd {
    Assert-RegularItem (Get-Item -LiteralPath $path)
    $v = Get-VHD -Path $path
    if ($v.Path -ne $path -or $v.VhdFormat -ne 'VHDX' -or $v.VhdType -ne 'Dynamic' -or $v.Size -ne $size -or
        $v.ParentPath -or !$v.DiskIdentifier -or ([guid]$v.DiskIdentifier) -ne ([guid]$record.vhd_id)) {
        throw 'The exchange VHDX does not match its recorded identity and capacity.'
    }
    return $v
}
function Get-MountedDisk([bool]$readOnly) {
    $v = Get-TestVhd
    $img = Get-DiskImage -ImagePath $path
    if (!$v.Attached -or !$img.Attached -or $img.ImagePath -ne $path -or $null -eq $v.DiskNumber) { throw 'Expected our host-mounted VHDX.' }
    $disks = @($img | Get-Disk)
    if ($disks.Count -ne 1 -or $disks[0].Number -ne $v.DiskNumber -or $disks[0].Size -ne $size -or
        $disks[0].IsBoot -ne $false -or $disks[0].IsSystem -ne $false -or
        $disks[0].IsReadOnly -ne $readOnly) { throw 'Storage and Hyper-V disk identity or access mismatch.' }
    return $disks[0]
}
function Get-DataRoot([bool]$readOnly) {
    $disk = Get-MountedDisk $readOnly
    if (([guid]$disk.Guid) -ne ([guid]$record.disk_guid)) { throw 'Unexpected GPT disk ID.' }
    $parts = @(Get-Partition -DiskNumber $disk.Number | Where-Object { ([guid]$_.GptType) -eq $basicData })
    if ($parts.Count -ne 1 -or ([guid]$parts[0].Guid) -ne ([guid]$record.partition_guid)) { throw 'Unexpected data partition.' }
    $part = $parts[0]
    if (!$part.DriveLetter -or $part.DriveLetter -eq [char]0) {
        $part | Add-PartitionAccessPath -AssignDriveLetter
        $part = Get-Partition -DiskNumber $disk.Number -PartitionNumber $part.PartitionNumber
    }
    $mounted = Get-Partition -DriveLetter $part.DriveLetter
    $vol = $mounted | Get-Volume
    if ($mounted.DiskNumber -ne $disk.Number -or $mounted.Guid -ne $part.Guid -or $vol.FileSystem -ne 'NTFS' -or
        $vol.FileSystemLabel -cne $label) { throw 'Drive letter did not resolve to the test volume.' }
    return "$($part.DriveLetter):\"
}
function Protect-KitRoot([string]$volumeRoot) {
    # Only results\ should be writable by the guest user who launches the staged kit.
    $acl = Get-Acl -LiteralPath $volumeRoot
    $acl.SetAccessRuleProtection($true, $false)
    foreach ($rule in @($acl.GetAccessRules($true, $false, [Security.Principal.SecurityIdentifier]))) {
        $acl.RemoveAccessRuleSpecific($rule)
    }
    foreach ($id in @('S-1-5-18', 'S-1-5-32-544', 'S-1-5-32-545')) {
        $sid = [Security.Principal.SecurityIdentifier]::new($id)
        $rights = if ($id -eq 'S-1-5-32-545') { 'ReadAndExecute' } else { 'FullControl' }
        $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($sid, $rights, 'ContainerInherit,ObjectInherit', 'None', 'Allow'))
    }
    $acl.SetOwner([Security.Principal.SecurityIdentifier]::new('S-1-5-32-544'))
    Set-Acl -LiteralPath $volumeRoot -AclObject $acl
}
function Save-Record {
    $temp = $receipt + '.' + [guid]::NewGuid().ToString('N') + '.tmp'
    try {
        [IO.File]::WriteAllText($temp, ($record | ConvertTo-Json), [Text.UTF8Encoding]::new($false))
        if ([IO.File]::Exists($receipt)) { [IO.File]::Replace($temp, $receipt, [Management.Automation.Language.NullString]::Value) }
        else { [IO.File]::Move($temp, $receipt) }
    } finally { if ([IO.File]::Exists($temp)) { [IO.File]::Delete($temp) } }
}
function Write-SessionReceipt($vm, $record, [string]$report, [string]$digest) {
    $path = $report + '.hyperv.json'
    $fields = [ordered]@{source='Hyper-V exchange disk'; vm_name=$vm.Name; vm_id=$vm.Id.ToString(); sha256=$digest;
        run_id=$record.run_id; vhd_id=$record.vhd_id; disk_guid=$record.disk_guid; partition_guid=$record.partition_guid; read_only=$true}
    if (Test-Path -LiteralPath $path) {
        Assert-RegularItem (Get-Item -LiteralPath $path)
        $existing = [IO.File]::ReadAllText($path) | ConvertFrom-Json
        foreach ($key in $fields.Keys) {
            if ($existing.$key -isnot ($fields[$key].GetType()) -or $existing.$key -cne $fields[$key]) { throw 'Conflicting guest session collection receipt.' }
        }
        return
    }
    $temp = $path + '.' + [guid]::NewGuid().ToString('N') + '.tmp'
    try {
        [IO.File]::WriteAllText($temp, ($fields | ConvertTo-Json), [Text.UTF8Encoding]::new($false))
        [IO.File]::Move($temp, $path)
    } finally { if ([IO.File]::Exists($temp)) { [IO.File]::Delete($temp) } }
}

$run = Get-LocalDirectory $WorkDirectory
$receipt = Join-Path $run.FullName 'test-disk.json'
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if (!$principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) -or ![Environment]::Is64BitProcess) {
    throw 'Use elevated 64-bit host PowerShell.'
}
$vm = Get-LabVM
$mutex = [Threading.Mutex]::new($false, "Global\DeskStream-TestDisk-$VMId")
$locked = $false
$ownedMount = $false
try {
    try { $locked = $mutex.WaitOne(0) } catch [Threading.AbandonedMutexException] { $locked = $true }
    if (!$locked) { throw 'Another exchange-disk operation is active for this VM.' }
    if ($Action -eq 'Attach') {
        if ((Test-Path -LiteralPath $receipt) -or !$KitDirectory -or !$Installer) { throw 'Supply a new run, a prepared kit, and the installer.' }
        $kit = Get-LocalDirectory $KitDirectory
        if ($kit.FullName -eq $run.FullName -or $run.FullName.StartsWith($kit.FullName + '\', 'OrdinalIgnoreCase')) { throw 'The input kit may not contain the output run.' }
        $exe = Get-Item -LiteralPath $Installer
        if ($exe -isnot [IO.FileInfo] -or $exe.Name -cne $installerName) { throw "Expected $installerName." }
        Assert-RegularItem $exe
        if (!$InstallerSha256) {
            $side = Get-Item -LiteralPath ($exe.FullName + '.sha256')
            $InstallerSha256 = Read-InstallerHash $side
        }
        if ((Get-FileHash -LiteralPath $exe.FullName).Hash -ne $InstallerSha256) { throw 'Installer SHA-256 mismatch.' }
        $runId = [guid]::NewGuid().ToString('N')
        $path = Join-Path $run.FullName "DeskStream-Test-$runId.vhdx"
        if (Test-Path -LiteralPath $path) { throw 'Expected a new disk path.' }
        $fresh = New-VHD -Path $path -SizeBytes $size -Dynamic
        if ($fresh.Path -ne $path -or $fresh.Attached -or !$fresh.DiskIdentifier -or ([guid]$fresh.DiskIdentifier) -eq [guid]::Empty) { throw 'Unexpected new VHD identity.' }
        $record = [pscustomobject]@{format=1; run_id=$runId; vm_id=$VMId.ToString(); vhd_path=$path; vhd_id=$fresh.DiskIdentifier.ToString();
            size_bytes=$size; disk_guid=$null; partition_guid=$null; label=$label; installer_sha256=$InstallerSha256;
            state='created'; attachment_id=$null}
        Save-Record
        Mount-VHD -Path $path -NoDriveLetter
        $ownedMount = $true
        $disk = Get-MountedDisk $false
        if ($disk.IsOffline) { $disk | Set-Disk -IsOffline $false }
        $disk = Get-MountedDisk $false
        if ($disk.PartitionStyle -ne 'RAW' -or $null -eq $disk.NumberOfPartitions -or $disk.NumberOfPartitions -ne 0) { throw 'Refusing to initialize a nonempty disk.' }
        $disk | Initialize-Disk -PartitionStyle GPT
        $disk = Get-MountedDisk $false
        $record.disk_guid = ([guid]$disk.Guid).ToString()
        $part = $disk | New-Partition -UseMaximumSize -GptType $basicData.ToString('B') -AssignDriveLetter
        $disk = Get-MountedDisk $false
        if (!$part.Guid -or $part.DiskNumber -ne $disk.Number -or ([guid]$part.GptType) -ne $basicData -or
            ([guid]$disk.Guid) -ne ([guid]$record.disk_guid)) { throw 'Refusing to format an unexpected partition.' }
        $record.partition_guid = ([guid]$part.Guid).ToString()
        Format-Volume -Partition $part -FileSystem NTFS -NewFileSystemLabel $label -Confirm:$false | Out-Null
        $root = Get-DataRoot $false
        Protect-KitRoot $root
        $results = [IO.Directory]::CreateDirectory((Join-Path $root 'results'))
        $acl = Get-Acl -LiteralPath $results.FullName
        $users = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-545')
        $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($users,'Modify','ContainerInherit,ObjectInherit','None','Allow'))
        Set-Acl -LiteralPath $results.FullName -AclObject $acl
        $destExe = Join-Path $root $installerName
        [IO.File]::Copy($exe.FullName, $destExe)
        if ((Get-FileHash -LiteralPath $destExe).Hash -ne $InstallerSha256) { throw 'Staged installer SHA-256 mismatch.' }
        [IO.File]::WriteAllText(($destExe + '.sha256'), "$($InstallerSha256.ToLowerInvariant())  $installerName", [Text.Encoding]::ASCII)
        Copy-Kit $kit $root
        Dismount-VHD -Path $path
        $ownedMount = $false
        if ((Get-DiskImage -ImagePath $path).Attached) { throw 'Host still owns the data disk.' }
        $record.state = 'prepared'
        Save-Record
        $vm = Get-LabVM
        $drive = Add-VMHardDiskDrive -VM $vm -ControllerType SCSI -Path $path -Passthru
        if ($drive.VMId -ne $VMId -or $drive.Path -ne $path -or $drive.ControllerType -ne 'SCSI' -or !$drive.Id) { throw 'Unexpected new SCSI attachment.' }
        $record.attachment_id = $drive.Id.ToString()
        $record.state = 'attached'
        Save-Record
    } else {
        if (!$GuestDiskOffline) { throw 'Close the guest disk workload, take the DSTREAMTEST disk offline inside the guest, then pass -GuestDiskOffline.' }
        Assert-RegularItem (Get-Item -LiteralPath $receipt)
        $record = [IO.File]::ReadAllText($receipt) | ConvertFrom-Json
        if ($record.format -ne 1 -or $record.run_id -cnotmatch '^[0-9a-f]{32}$' -or $record.vm_id -ne $VMId.ToString() -or
            $record.size_bytes -ne $size -or $record.label -cne $label -or $record.state -notin @('attached','collecting','collected')) { throw 'Unexpected exchange-disk receipt.' }
        $path = Join-Path $run.FullName "DeskStream-Test-$($record.run_id).vhdx"
        if ($record.vhd_path -ne $path) { throw 'Recorded VHDX is outside this run.' }
        $null = Get-TestVhd
        $attached = @(Get-VMHardDiskDrive -VM (Get-LabVM) | Where-Object Path -eq $path)
        if ($attached.Count) {
            if ($attached.Count -ne 1 -or $attached[0].VMId -ne $VMId -or $attached[0].ControllerType -ne 'SCSI' -or
                $attached[0].Id.ToString() -ne $record.attachment_id) { throw 'Unexpected test disk attachment.' }
            $record.state = 'collecting'
            Save-Record
            Remove-VMHardDiskDrive -VMHardDiskDrive $attached[0] -Confirm:$false
        } elseif ($record.state -eq 'attached') { throw 'Test disk is missing from the identified guest.' }
        if ((Get-TestVhd).Attached -or (Get-DiskImage -ImagePath $path).Attached) { throw 'Exchange VHDX is still in use.' }
        Mount-VHD -Path $path -ReadOnly -NoDriveLetter
        $ownedMount = $true
        $disk = Get-MountedDisk $true
        if ($disk.IsOffline) { $disk | Set-Disk -IsOffline $false }
        $results = Get-Item -LiteralPath (Join-Path (Get-DataRoot $true) 'results')
        Assert-RegularItem $results
        if ($results -isnot [IO.DirectoryInfo]) { throw 'Expected results directory.' }
        $out = [IO.Directory]::CreateDirectory((Join-Path $run.FullName 'collected'))
        Assert-RegularItem $out
        $copied = 0
        foreach ($file in $results.GetFiles()) {
            if ($file.Name -cnotin @('guest-session.jsonl','guest-test.json','installed.json','installer-acceptance.json') -and
                $file.Name -cnotmatch '^guest-diagnostic-[0-9]{8}-[0-9]{6}-[0-9a-f]{32}\.json$') { continue }
            Assert-RegularItem $file
            if ($file.Length -le 0 -or $file.Length -gt 64MB) { throw "Unexpected evidence size: $($file.Name)" }
            $dest = Join-Path $out.FullName $file.Name
            $digest = (Get-FileHash -LiteralPath $file.FullName).Hash
            if ([IO.File]::Exists($dest)) {
                Assert-RegularItem (Get-Item -LiteralPath $dest)
                if ((Get-FileHash -LiteralPath $dest).Hash -ne $digest) { throw "Conflicting evidence: $($file.Name)" }
            } else {
                $temp = $dest + '.' + [guid]::NewGuid().ToString('N') + '.tmp'
                try {
                    [IO.File]::Copy($file.FullName, $temp)
                    if ((Get-FileHash -LiteralPath $temp).Hash -ne $digest) { throw "Evidence hash mismatch: $($file.Name)" }
                    [IO.File]::Move($temp, $dest)
                } finally { if ([IO.File]::Exists($temp)) { [IO.File]::Delete($temp) } }
            }
            if ($file.Name -ceq 'guest-session.jsonl') { Write-SessionReceipt $vm $record $dest $digest }
            $copied++
        }
        if (!$copied) { throw 'No recognized evidence found in results on the test disk.' }
        $record.state = 'collected'
        Save-Record
    }
    $record
} finally {
    try { if ($ownedMount) { Dismount-VHD -Path $path } }
    finally {
        if ($locked) { $mutex.ReleaseMutex() }
        $mutex.Dispose()
    }
}
