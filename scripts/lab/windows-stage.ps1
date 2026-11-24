# Stage the installation inputs in the dedicated Windows guest over PowerShell Direct.
# The installer and all interactive desktop tests are run by the operator in the guest.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Installer,
    [Parameter(Mandatory)][string]$CertificatePath,
    [Parameter(Mandatory)][ValidatePattern('^[0-9A-Fa-f]{64}$')][string]$CertificateSha256,
    [Parameter(Mandatory)][pscredential]$GuestCredential,
    [string]$AudioDriverArchive,
    [ValidateRange(0,255)][int]$PrivateSubnet = 247
)

$ErrorActionPreference = 'Stop'
$vm = Get-VM -Name 'DeskStream-Win11-Test'
if ($vm.Notes -ne 'DeskStream local Windows guest test lab (v1)' -or $vm.State -ne 'Running') {
    throw 'Start the dedicated DeskStream guest before staging.'
}
$file = Get-Item -LiteralPath $Installer
$expected = ((Get-Content -LiteralPath ($file.FullName + '.sha256') -Raw).Trim() -split '\s+')[0]
if ($file.Extension -ine '.exe' -or $expected -notmatch '^[A-Fa-f0-9]{64}$' -or (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash -ne $expected) {
    throw 'Installer does not match its adjacent .exe.sha256 file.'
}
$cert = Get-Item -LiteralPath $CertificatePath
$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$files = [ordered]@{
    $file.Name = $file.FullName
    ($file.Name + '.sha256') = $file.FullName + '.sha256'
    'ca.crt' = $cert.FullName
    'Set-RelayEndpoint.ps1' = (Join-Path $PSScriptRoot 'Set-RelayEndpoint.ps1')
    'test-install-vm.ps1' = (Join-Path $repo 'packaging/test-install-vm.ps1')
    'Start-GuiMeasurement.ps1' = (Join-Path $PSScriptRoot 'Start-GuiMeasurement.ps1')
    'desktop-probe.ps1' = (Join-Path $repo 'scripts/desktop-probe.ps1')
    'DesktopProbe.cs' = (Join-Path $repo 'scripts/DesktopProbe.cs')
}
if ($AudioDriverArchive) {
    $audio = Get-Item -LiteralPath $AudioDriverArchive
    $audioHash = (Get-FileHash -LiteralPath $audio.FullName -Algorithm SHA256).Hash
    if ($audioHash -ne 'BC44E8974191A5A2427D6C979E2DAB08DBB09925F3F435DFA2F0BA3E45B6EB90') {
        throw 'Audio archive differs from the vendor Pack 46 verified in windows-guest.md.'
    }
    $files['VBCABLE_Driver_Pack46.zip'] = $audio.FullName
}
$hashes = @{}
foreach ($entry in $files.GetEnumerator()) {
    if ($entry.Key -eq $file.Name) { $hashes[$entry.Key] = $expected }
    else { $hashes[$entry.Key] = (Get-FileHash -LiteralPath $entry.Value -Algorithm SHA256).Hash }
}
$stage = 'C:\Program Files\DeskStream-VM-Lab\stage'
$session = New-PSSession -VMId $vm.Id -Credential $GuestCredential
try {
    Invoke-Command -Session $session -ArgumentList $stage -ScriptBlock {
        param($Path)
        $ErrorActionPreference = 'Stop'
        $model = Get-CimInstance Win32_ComputerSystem
        if ($model.Manufacturer -ne 'Microsoft Corporation' -or $model.Model -ne 'Virtual Machine') { throw 'Unexpected guest hardware.' }
        $null = New-Item -Path $Path -ItemType Directory -Force
    }
    foreach ($entry in $files.GetEnumerator()) {
        Copy-Item -LiteralPath $entry.Value -Destination (Join-Path $stage $entry.Key) -ToSession $session -Force
    }
    Invoke-Command -Session $session -ArgumentList $stage,$file.Name,$hashes,$CertificateSha256,"192.168.$PrivateSubnet.1" -ScriptBlock {
        param($Path, $Name, $Hashes, $CaHash, $Gateway)
        $ErrorActionPreference = 'Stop'
        $guestInstaller = Join-Path $Path $Name
        foreach ($entry in $Hashes.GetEnumerator()) {
            if ((Get-FileHash -LiteralPath (Join-Path $Path $entry.Key) -Algorithm SHA256).Hash -ne $entry.Value) {
                throw "Guest staged file hash mismatch: $($entry.Key)"
            }
        }
        & (Join-Path $Path 'Set-RelayEndpoint.ps1') -Gateway $Gateway -CertificatePath (Join-Path $Path 'ca.crt') -CertificateSha256 $CaHash -Store LocalMachine
        [pscustomobject]@{ Guest = $env:COMPUTERNAME; Installer = $guestInstaller; SHA256 = $Hashes[$Name]; FilesVerified = $Hashes.Count; Directory = $Path }
    }
} finally { Remove-PSSession $session }
