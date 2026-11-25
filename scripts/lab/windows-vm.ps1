# Use Windows PowerShell 5.1 on the host. Status is read-only.
[CmdletBinding()]
param(
    [ValidateSet('Status', 'Create', 'Start', 'ConfigureGuest', 'Checkpoint')]
    [string]$Action = 'Status',
    [string]$IsoPath,
    [pscredential]$GuestCredential,
    [ValidateRange(0,255)][int]$PrivateSubnet = 247,
    [ValidateSet('Clean', 'Installed')][string]$Checkpoint = 'Clean'
)

$ErrorActionPreference = 'Stop'
$vmName = 'DeskStream-Win11-Test'
$switchName = 'DeskStream-Lab'
$marker = 'DeskStream local Windows guest test lab (v1)'
$hostAddress = "192.168.$PrivateSubnet.1"
$guestAddress = "192.168.$PrivateSubnet.2"
$nicName = 'DeskStreamLab'
$setupNic = 'WindowsSetup'
$root = Join-Path ([Environment]::GetFolderPath('CommonApplicationData')) 'Microsoft\Windows\Hyper-V\DeskStream-VM-Lab'
$vhdPath = Join-Path $root ($vmName + '.vhdx')
$role = Get-CimInstance Win32_OptionalFeature -Filter "Name='Microsoft-Hyper-V-All'"
$vmms = Get-Service -Name vmms -ErrorAction SilentlyContinue
$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
$module = Get-Module -ListAvailable -Name Hyper-V

if ($Action -eq 'Status') {
    $state = 'Unavailable'
    if ($module -and $vmms.Status -eq 'Running') {
        try {
            $found = Get-VM -ErrorAction Stop | Where-Object Name -eq $vmName
            $state = if ($found) { [string]$found.State } else { 'Missing' }
        } catch { $state = 'Cannot enumerate VMs with current privileges' }
    }
    return [pscustomobject]@{
        Computer = $env:COMPUTERNAME; Elevated = $admin; HyperVFeatureState = $role.InstallState
        ManagementModule = [bool]$module; VMMS = [string]$vmms.Status; VM = $vmName; VMState = $state
        LabSwitch = $switchName; HostAddress = $hostAddress; GuestAddress = $guestAddress
    }
}

if (-not $admin -or -not $module -or $vmms.Status -ne 'Running') {
    throw 'An elevated host PowerShell with the Hyper-V role, management tools, and running vmms is required. Run Status for details.'
}

# Overlapping prefixes can be narrower or wider than the lab /24.
function Test-LabRouteConflict([string]$Prefix) {
    $parts = $Prefix.Split('/')
    $length = [int]$parts[1]
    if ($length -eq 0) { return $false }
    $base = [Net.IPAddress]::Parse("192.168.$PrivateSubnet.0").GetAddressBytes()
    $network = [Net.IPAddress]::Parse($parts[0]).GetAddressBytes()
    $bits = [Math]::Min(24, $length)
    for ($i = 0; $bits -gt 0; $i++) {
        $check = [Math]::Min(8, $bits)
        if (($base[$i] -shr (8 - $check)) -ne ($network[$i] -shr (8 - $check))) { return $false }
        $bits -= $check
    }
    return $true
}

$vm = Get-VM | Where-Object Name -eq $vmName
if ($vm -and ($vm.Notes -ne $marker -or $vm.Generation -ne 2)) { throw "An unrelated VM already owns the name $vmName." }
if ($Action -ne 'Create' -and -not $vm) { throw "Create $vmName first." }
if ($Action -eq 'Start') {
    if ($vm.State -eq 'Off') { Start-VM -VM $vm }
    elseif ($vm.State -ne 'Running') { throw "VM is $($vm.State). Resume or shut down the guest before starting it." }
    return Get-VM -Name $vmName | Select-Object Name, State, Status
}
if ($Action -eq 'Checkpoint') {
    $name = "DeskStream-$Checkpoint"
    $existing = Get-VMSnapshot -VM $vm | Where-Object Name -eq $name
    if (-not $existing) { Checkpoint-VM -VM $vm -SnapshotName $name }
    return Get-VMSnapshot -VM $vm | Where-Object Name -eq $name | Select-Object VMName, Name, CreationTime, Id
}
if ($Action -eq 'ConfigureGuest') {
    if (-not $GuestCredential) { throw 'Supply -GuestCredential (Get-Credential) for a guest administrator after Windows setup.' }
    if ($vm.State -ne 'Running') { throw 'Start the installed guest first.' }
    $nic = Get-VMNetworkAdapter -VM $vm -Name $nicName
    if ($nic.SwitchName -ne $switchName -or -not (Get-NetIPAddress -InterfaceAlias "vEthernet ($switchName)" -IPAddress $hostAddress -ErrorAction SilentlyContinue)) {
        throw 'The selected subnet or switch does not match the host lab gateway.'
    }
    $observedAddress = Invoke-Command -VMId $vm.Id -Credential $GuestCredential -ArgumentList $nic.MacAddress,$guestAddress -ScriptBlock {
        param($Mac, $Address)
        $ErrorActionPreference = 'Stop'
        $adapters = @(Get-NetAdapter | Where-Object { ($_.MacAddress -replace '[-:]','') -eq $Mac })
        if ($adapters.Count -ne 1) { throw 'Could not identify the lab adapter by its Hyper-V MAC.' }
        $index = $adapters[0].InterfaceIndex
        $active = @(Get-NetIPAddress -AddressFamily IPv4 -InterfaceIndex $index | Where-Object {
            $_.IPAddress -notlike '169.254.*' -and $_.IPAddress -ne $Address
        })
        if ($active) { throw 'An unexpected IPv4 address is in use on the lab adapter. Inspect this guest before continuing.' }
        if (-not (Get-NetIPAddress -InterfaceIndex $index -IPAddress $Address -ErrorAction SilentlyContinue)) {
            New-NetIPAddress -AddressFamily IPv4 -IPAddress $Address -InterfaceIndex $index -PrefixLength 24 | Out-Null
        }
        (Get-NetIPAddress -InterfaceIndex $index -IPAddress $Address -AddressFamily IPv4).IPAddress
    }
    if ($observedAddress -ne $guestAddress) { throw 'Guest did not report the requested lab address.' }
    $setup = Get-VMNetworkAdapter -VM $vm -Name $setupNic -ErrorAction SilentlyContinue
    if ($setup -and $setup.SwitchName) { Disconnect-VMNetworkAdapter -VMNetworkAdapter $setup }
    foreach ($dvd in @(Get-VMDvdDrive -VM $vm | Where-Object Path)) { Set-VMDvdDrive -VMDvdDrive $dvd -Path $null }
    return [pscustomobject]@{ Guest = $vmName; Address = $observedAddress; HostAddress = $hostAddress; SetupNetwork = 'Disconnected'; InstallationMedia = 'Ejected' }
}

if (-not $IsoPath) { throw 'Create requires -IsoPath pointing to the current Microsoft zh-CN x64 multi-edition ISO.' }
if ($vm -and $vm.State -ne 'Off') { throw 'Create can configure hardware only while the lab guest is off.' }
if ($vm) {
    $existingNic = Get-VMNetworkAdapter -VM $vm -Name $setupNic -ErrorAction SilentlyContinue
    if ($existingNic -and -not $existingNic.SwitchName) { throw 'The setup network was detached from this guest. Use Start for the installed guest.' }
}
$media = & (Join-Path $PSScriptRoot 'windows-media.ps1') -IsoPath $IsoPath
$switch = Get-VMSwitch | Where-Object Name -eq $switchName
if ($switch -and ($switch.Notes -ne $marker -or $switch.SwitchType -ne 'Internal')) {
    throw "An unrelated switch already owns the name $switchName."
}
$alias = "vEthernet ($switchName)"
$conflicts = Get-NetRoute -AddressFamily IPv4 | Where-Object {
    (-not $switch -or $_.InterfaceAlias -ne $alias) -and (Test-LabRouteConflict $_.DestinationPrefix)
}
if ($conflicts) { throw "The lab subnet 192.168.$PrivateSubnet.0/24 overlaps existing routes: $($conflicts.DestinationPrefix -join ', '). Pick a free -PrivateSubnet and configure both relay endpoints accordingly." }
$default = Get-VMSwitch | Where-Object Id -eq ([guid]'c08cb7b8-9b3c-408e-8e30-5e16a3aeb444')
if (-not $default) { throw 'The Windows Hyper-V Default Switch for installation was not found.' }
if (-not $vm -and (Test-Path -LiteralPath $vhdPath)) { throw "A disk already exists at $vhdPath. Inspect it before creating a new VM." }
if (-not $switch) { $switch = New-VMSwitch -Name $switchName -SwitchType Internal -Notes $marker }
$adapter = $null
for ($i = 0; $i -lt 20 -and -not $adapter; $i++) {
    $adapter = Get-NetAdapter -Name $alias -ErrorAction SilentlyContinue
    if (-not $adapter) { Start-Sleep -Seconds 1 }
}
if (-not $adapter) { throw "Internal switch adapter $alias did not become available." }
$current = @(Get-NetIPAddress -AddressFamily IPv4 -InterfaceIndex $adapter.ifIndex -ErrorAction SilentlyContinue)
if ($current | Where-Object { $_.IPAddress -notlike '169.254.*' -and ($_.IPAddress -ne $hostAddress -or $_.PrefixLength -ne 24) }) {
    throw "Unexpected address on $alias."
}
if (-not ($current | Where-Object IPAddress -eq $hostAddress)) {
    New-NetIPAddress -InterfaceIndex $adapter.ifIndex -IPAddress $hostAddress -PrefixLength 24 | Out-Null
}
$newGuest = -not $vm
if ($newGuest) {
    $null = New-Item -Path $root -ItemType Directory -Force
    $vm = New-VM -Name $vmName -Path $root -Generation 2 -MemoryStartupBytes 8GB -NewVHDPath $vhdPath -NewVHDSizeBytes 100GB
    Set-VM -VM $vm -Notes $marker
}
$disk = @(Get-VMHardDiskDrive -VM $vm)
if ($disk.Count -ne 1 -or $disk[0].Path -ne $vhdPath) { throw 'The lab VM does not have its expected system disk.' }
if ((Get-VHD -Path $vhdPath).Size -ne 100GB) { throw 'The lab guest system disk must have a 100 GiB virtual capacity.' }
Set-VM -VM $vm -AutomaticStartAction Nothing -AutomaticCheckpointsEnabled $false -CheckpointType Production
Set-VMProcessor -VM $vm -Count 6
Set-VMFirmware -VM $vm -EnableSecureBoot On -SecureBootTemplate 'MicrosoftWindows'
if (-not (Get-VMSecurity -VM $vm).TpmEnabled) {
    # Before its first boot Hyper-V can return a four-byte header without a key.
    [byte[]]$protector = Get-VMKeyProtector -VM $vm
    if ($newGuest -or $protector.Length -le 4) {
        if (-not $newGuest -and (@(Get-VMSnapshot -VM $vm).Count -or
            @(Get-VMDvdDrive -VM $vm | Where-Object Path).Count -or (Get-VHD -Path $vhdPath).FileSize -gt 16MB)) {
            throw 'Existing guest has an incomplete TPM protector. Inspect its disks and checkpoints before replacing it.'
        }
        Set-VMKeyProtector -VM $vm -NewLocalKeyProtector
    }
    Enable-VMTPM -VM $vm
}
# New-VM creates one disconnected adapter. Reuse it rather than leaving a third adapter.
$labNic = Get-VMNetworkAdapter -VM $vm -Name $nicName -ErrorAction SilentlyContinue
if (-not $labNic) {
    $unused = @(Get-VMNetworkAdapter -VM $vm | Where-Object { -not $_.SwitchName -and $_.Name -ne $setupNic })
    if ($unused.Count -eq 1) { Rename-VMNetworkAdapter -VMNetworkAdapter $unused[0] -NewName $nicName }
    else { Add-VMNetworkAdapter -VM $vm -Name $nicName }
    $labNic = Get-VMNetworkAdapter -VM $vm -Name $nicName
}
Connect-VMNetworkAdapter -VMNetworkAdapter $labNic -SwitchName $switchName
$setup = Get-VMNetworkAdapter -VM $vm -Name $setupNic -ErrorAction SilentlyContinue
if (-not $setup) { Add-VMNetworkAdapter -VM $vm -Name $setupNic -SwitchName $default.Name }
else { Connect-VMNetworkAdapter -VMNetworkAdapter $setup -SwitchName $default.Name }
$dvd = @(Get-VMDvdDrive -VM $vm)
if ($dvd.Count -gt 1) { throw 'Unexpected number of DVD drives on the lab VM.' }
if (-not $dvd) { $drive = Add-VMDvdDrive -VM $vm -Path $media.Path -PassThru }
else { $drive = $dvd[0]; Set-VMDvdDrive -VMDvdDrive $drive -Path $media.Path }
Set-VMFirmware -VM $vm -FirstBootDevice $drive
[pscustomobject]@{ Guest = $vmName; Disk = $vhdPath; MediaSHA256 = $media.SHA256; Generation = $vm.Generation; TPM = (Get-VMSecurity -VM $vm).TpmEnabled; HostAddress = $hostAddress; GuestAddress = $guestAddress }
