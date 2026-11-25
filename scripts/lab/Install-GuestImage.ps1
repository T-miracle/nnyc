# Apply the official Windows image to the original, empty VHDX of the dedicated Gen2 lab VM.
# Run from elevated 64-bit Windows PowerShell with the VM shut down. The next boot enters Windows OOBE.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][guid]$VMId,
    [Parameter(Mandatory)][string]$IsoPath
)
$ErrorActionPreference = 'Stop'
$vmName = 'DeskStream-Win11-Test'
$marker = 'DeskStream local Windows guest test lab (v1)'
$knownHash = 'B795B52D598BF8FDEA5975844731F4A50C5713876CEFC513884354272B023AF0'
$path = Join-Path ([Environment]::GetFolderPath('CommonApplicationData')) "Microsoft\Windows\Hyper-V\DeskStream-VM-Lab\$vmName.vhdx"
$espType = '{c12a7328-f81f-11d2-ba4b-00a0c93ec93b}'
$msrType = '{e3c9e316-0b5c-4db8-817d-f92df00215ae}'
$dataType = '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}'

function Get-LabDisk {
    $file = Get-VHD -Path $path
    $image = Get-DiskImage -ImagePath $path
    if (!$file.Attached -or !$image.Attached -or $null -eq $file.DiskNumber) { throw 'The lab VHDX is not mounted.' }
    $disks = @($image | Get-Disk)
    if ($disks.Count -ne 1 -or $disks[0].Number -ne $file.DiskNumber -or $disks[0].Size -ne 100GB -or
        $disks[0].IsSystem -or $disks[0].IsBoot -or $disks[0].IsReadOnly) {
        throw 'Storage and Hyper-V did not identify the same non-system, writable 100 GiB lab disk.'
    }
    return $disks[0]
}
function Assert-LabVolume($disk, $partition, [string]$type, [string]$fileSystem) {
    $mounted = Get-Partition -DriveLetter $partition.DriveLetter
    $volume = $mounted | Get-Volume
    if ($mounted.DiskNumber -ne $disk.Number -or $mounted.PartitionNumber -ne $partition.PartitionNumber -or
        ([guid]$mounted.GptType) -ne ([guid]$type) -or $volume.FileSystem -ne $fileSystem) {
        throw "Refusing to use drive $($partition.DriveLetter): its volume does not match the lab partition."
    }
}

$principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (!$principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) -or ![Environment]::Is64BitProcess) {
    throw 'Run in elevated 64-bit Windows PowerShell.'
}
$vm = Get-VM -Id $VMId
if ($VMId -eq [guid]::Empty -or $vm.Name -ne $vmName -or $vm.Notes -ne $marker -or
    $vm.Generation -ne 2 -or $vm.State -ne 'Off') { throw 'Expected the identified lab VM, shut down.' }
$drives = @(Get-VMHardDiskDrive -VM $vm)
if ($drives.Count -ne 1 -or $drives[0].Path -ne $path) { throw 'Unexpected lab VM disk path or disk count.' }
$diskFile = Get-VHD -Path $path
if ($diskFile.VhdFormat -ne 'VHDX' -or $diskFile.VhdType -ne 'Dynamic' -or $diskFile.Size -ne 100GB -or
    $diskFile.ParentPath -or $diskFile.Attached) { throw 'Expected the original, unmounted dynamic 100 GiB VHDX.' }
$iso = (Get-Item -LiteralPath $IsoPath).FullName
if ([IO.Path]::GetExtension($iso) -ine '.iso' -or (Get-FileHash -LiteralPath $iso -Algorithm SHA256).Hash -ne $knownHash) {
    throw 'The ISO does not match the tested official x64 Simplified Chinese Windows 11 image.'
}

$ownISO = $false
$ownVHD = $false
try {
    $isoImage = Get-DiskImage -ImagePath $iso
    if (!$isoImage.Attached) {
        $isoImage = Mount-DiskImage -ImagePath $iso -Access ReadOnly -PassThru
        $ownISO = $true
    }
    $media = @($isoImage | Get-Volume)
    if ($media.Count -ne 1 -or !$media[0].DriveLetter) { throw 'The Windows ISO needs one mounted drive letter.' }
    $sources = "$($media[0].DriveLetter):\sources"
    $images = @(Get-Item -LiteralPath "$sources\install.wim","$sources\install.esd" -ErrorAction SilentlyContinue)
    if ($images.Count -ne 1) { throw 'Expected a single official install.wim or install.esd.' }
    $imagePath = $images[0].FullName
    $pro = @(foreach ($entry in (Get-WindowsImage -ImagePath $imagePath)) {
        $details = Get-WindowsImage -ImagePath $imagePath -Index $entry.ImageIndex
        if ($details.EditionId -eq 'Professional' -and $details.InstallationType -eq 'Client' -and
            [string]$details.Architecture -in @('9','x64','amd64') -and $details.ImageName -like 'Windows 11 *') { $details }
    })
    if ($pro.Count -ne 1) { throw 'Could not uniquely identify ordinary x64 Windows 11 Professional.' }
    Write-Output "Selected Windows image $($pro[0].ImageIndex): $($pro[0].ImageName) ($($pro[0].EditionId))."
    $used = @((Get-Volume).DriveLetter) + @((Get-PSDrive -PSProvider FileSystem).Name)
    $letters = @('SRWTVUYZQPONMLKJIHGFE'.ToCharArray() | Where-Object { $used -notcontains [string]$_ })
    if ($letters.Count -lt 2) { throw 'No two free letters for the lab EFI and Windows partitions.' }

    Mount-VHD -Path $path -NoDriveLetter
    $ownVHD = $true
    $disk = Get-LabDisk
    if ($disk.PartitionStyle -ne 'RAW' -or $null -eq $disk.NumberOfPartitions -or $disk.NumberOfPartitions -ne 0 -or
        @(Get-Partition | Where-Object DiskNumber -eq $disk.Number).Count -ne 0) {
        throw 'Refusing to initialize a disk containing any existing partition or partition table.'
    }
    if ($disk.IsOffline) {
        $disk | Set-Disk -IsOffline $false
        $disk = Get-LabDisk
    }
    if ($disk.PartitionStyle -ne 'RAW' -or $disk.NumberOfPartitions -ne 0) { throw 'The lab disk is no longer empty.' }
    $disk | Initialize-Disk -PartitionStyle GPT
    $disk = Get-LabDisk
    $esp = $disk | New-Partition -Size 300MB -GptType $espType -DriveLetter $letters[0]
    Format-Volume -Partition $esp -FileSystem FAT32 -NewFileSystemLabel 'LAB-EFI' -Confirm:$false | Out-Null
    $reserved = @(Get-Partition -DiskNumber $disk.Number | Where-Object { ([guid]$_.GptType) -eq ([guid]$msrType) })
    if (!$reserved.Count) { $disk | New-Partition -Size 16MB -GptType $msrType | Out-Null }
    $windows = $disk | New-Partition -UseMaximumSize -GptType $dataType -DriveLetter $letters[1]
    Format-Volume -Partition $windows -FileSystem NTFS -NewFileSystemLabel 'LAB-WINDOWS' -Confirm:$false | Out-Null
    $disk = Get-LabDisk
    Assert-LabVolume $disk $esp $espType FAT32
    Assert-LabVolume $disk $windows $dataType NTFS
    $osRoot = "$($windows.DriveLetter):\"
    $efiDrive = "$($esp.DriveLetter):"
    Write-Output "Applying index $($pro[0].ImageIndex) to the lab VHDX on disk $($disk.Number)."
    & "$env:SystemRoot\System32\dism.exe" /English /Apply-Image "/ImageFile:$imagePath" "/Index:$($pro[0].ImageIndex)" "/ApplyDir:$osRoot" /CheckIntegrity
    if ($LASTEXITCODE -ne 0) { throw "DISM image application failed ($LASTEXITCODE)." }

    $disk = Get-LabDisk
    Assert-LabVolume $disk $esp $espType FAT32
    Assert-LabVolume $disk $windows $dataType NTFS
    # An explicit /s for the lab ESP also suppresses changes to the host UEFI NVRAM.
    & "$env:SystemRoot\System32\bcdboot.exe" "${osRoot}Windows" /s $efiDrive /f UEFI
    if ($LASTEXITCODE -ne 0) { throw "Creating the lab EFI boot files failed ($LASTEXITCODE)." }
    foreach ($file in @("${efiDrive}\EFI\Microsoft\Boot\BCD","${efiDrive}\EFI\Boot\bootx64.efi","${osRoot}Windows\System32\oobe\msoobe.exe")) {
        if (!(Test-Path -LiteralPath $file -PathType Leaf)) { throw "Missing deployed guest file: $file" }
    }
    [pscustomobject]@{VMId=$VMId; VHDX=$path; Edition=$pro[0].EditionId; ImageIndex=$pro[0].ImageIndex; Firmware='UEFI'; NextBoot='Windows OOBE'}
} finally {
    try { if ($ownVHD) { Dismount-VHD -Path $path } }
    finally { if ($ownISO) { Dismount-DiskImage -ImagePath $iso | Out-Null } }
}
