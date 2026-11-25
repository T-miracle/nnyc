# Run in an elevated Windows PowerShell on the Hyper-V host. Copies public lab inputs only.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][guid]$VMId,
    [Parameter(Mandatory)][string]$Installer,
    [Parameter(Mandatory)][string]$CertificatePath,
    [Parameter(Mandatory)][ValidatePattern('^[0-9A-Fa-f]{64}$')][string]$CertificateSha256,
    [Parameter(Mandatory)][string]$ReceiptPath,
    [string]$AudioDriverArchive,
    [ValidateRange(0,255)][int]$PrivateSubnet = 247
)

$ErrorActionPreference = 'Stop'
$utf8 = [Text.UTF8Encoding]::new($false)
$vmName = 'DeskStream-Win11-Test'
$marker = 'DeskStream local Windows guest test lab (v1)'
$stage = 'C:\Program Files\DeskStream-VM-Lab\stage'
$desktop = 'C:\Users\Public\Desktop\Start-GuestLab.cmd'
$releaseName = 'DeskStream-0.1.1-windows-x64.exe'
$releaseHash = '63F973662A080436256CD3340DA9CE94823F19273E234861F2C2EFAC8F985D89'
$gateway = "192.168.$PrivateSubnet.1"
$receiptFile = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($ReceiptPath)
if ([IO.Directory]::Exists($receiptFile)) { $receiptFile = Join-Path $receiptFile 'guest-stage-receipt.json' }
$work = Split-Path -Parent $receiptFile
$runId = [guid]::NewGuid().ToString('N')
$receipt = [ordered]@{
    vm_name = $vmName; vm_id = $VMId.ToString(); status = 'running'; step = 'preflight'
    started_utc = [DateTime]::UtcNow.ToString('o'); finished_utc = $null; checkpoint_id = $null
    service_originally_enabled = $null; service_restored = $null; desktop = $desktop
    copies = [Collections.Generic.List[object]]::new(); error = $null
}

# Reserve a fresh receipt. Atomically publish progress so the unelevated caller can poll the file.
$receiptStream = [IO.File]::Open($receiptFile, 'CreateNew', 'Write', 'None')
$receiptStream.Dispose()
function Save-Progress {
    $next = Join-Path $work "$runId.progress.tmp"
    [IO.File]::WriteAllText($next, ($receipt | ConvertTo-Json -Depth 4), $utf8)
    # A polling reader on Windows can briefly hold the receipt without FILE_SHARE_DELETE.
    for ($attempt = 1; ; $attempt++) {
        try {
            [IO.File]::Replace($next, $receiptFile, [Management.Automation.Language.NullString]::Value)
            return
        } catch [IO.IOException] {
            if (($_.Exception.GetBaseException().HResult -band 0xffff) -ne 32 -or $attempt -ge 4) { throw }
            Start-Sleep -Milliseconds 100
        }
    }
}
function Set-StageStep([string]$Step) {
    $receipt.step = $Step
    Save-Progress
}

$lock = [Threading.Mutex]::new($false, "Global\DeskStream-SendGuestLab-$VMId")
$acquired = $false
$restoreService = $false
try {
    Set-StageStep 'preflight'
    try { $acquired = $lock.WaitOne(0) }
    catch [Threading.AbandonedMutexException] { $acquired = $true }
    if (-not $acquired) { throw 'Another staging run is active for this VM.' }

    $vm = Get-VM -Id $VMId
    if ($vm.Id -ne $VMId -or $vm.Name -cne $vmName -or $vm.Generation -ne 2 -or
        $vm.Notes -ne $marker -or $vm.State -ne 'Running') {
        throw 'Expected the running, marked generation 2 DeskStream test VM with the supplied ID.'
    }
    $switch = Get-VMSwitch -Name 'DeskStream-Lab'
    $nics = @(Get-VMNetworkAdapter -VM $vm | Where-Object Name -eq 'DeskStreamLab')
    if ($switch.SwitchType -ne 'Internal' -or $switch.Notes -ne $marker -or
        $nics.Count -ne 1 -or $nics[0].SwitchId -ne $switch.Id -or
        $nics[0].MacAddress -notmatch '^[0-9a-f]{12}$' -or $nics[0].MacAddress -eq '000000000000') {
        throw 'The lab adapter or internal switch does not match the dedicated VM lab.'
    }
    $gatewayAddress = Get-NetIPAddress -AddressFamily IPv4 -InterfaceAlias 'vEthernet (DeskStream-Lab)' -IPAddress $gateway
    if ($gatewayAddress.PrefixLength -ne 24) { throw 'The host lab gateway must use the expected /24 prefix.' }
    $componentId = "Microsoft:$VMId\6C09BB55-D683-4DA0-8931-C9BF705F6480"
    $services = @(Get-VMIntegrationService -VM $vm | Where-Object Id -eq $componentId)
    if ($services.Count -ne 1) { throw 'Expected exactly one guest file-copy integration service.' }
    $service = $services[0]
    $receipt.service_originally_enabled = $service.Enabled

    $package = Get-Item -LiteralPath $Installer
    $sidecar = Get-Item -LiteralPath ($package.FullName + '.sha256')
    $checksum = ((Get-Content -Raw -LiteralPath $sidecar.FullName).Trim() -split '\s+')
    if ($package.Name -ine $releaseName -or $checksum.Count -ne 2 -or $checksum[1] -ine $releaseName -or
        $checksum[0] -ine $releaseHash -or (Get-FileHash -LiteralPath $package.FullName -Algorithm SHA256).Hash -ne $releaseHash) {
        throw 'Installer or checksum does not match the pinned DeskStream release.'
    }
    # Use the public DER in the local run directory. The Hyper-V service cannot read a WSL user UNC path.
    $certFile = (Get-Item -LiteralPath $CertificatePath).FullName
    $raw = [IO.File]::ReadAllBytes($certFile)
    if ([Security.Cryptography.X509Certificates.X509Certificate2]::GetCertContentType($raw) -ne 'Cert') {
        throw 'Expected a public CA certificate.'
    }
    $cert = [Security.Cryptography.X509Certificates.X509Certificate2]::new($raw)
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        $digest = [BitConverter]::ToString($sha.ComputeHash($cert.RawData)).Replace('-', '')
        if ($cert.HasPrivateKey -or $cert.Subject -notlike 'CN=DeskStream VM Lab *' -or $digest -ne $CertificateSha256) {
            throw 'Lab CA DER fingerprint or subject mismatch.'
        }
        $localCert = Join-Path $work "$runId.ca.crt"
        [IO.File]::WriteAllBytes($localCert, $cert.RawData)
    } finally { $sha.Dispose(); $cert.Dispose() }
    $localConfig = Join-Path $work "$runId.lab-config.json"
    $config = [ordered]@{
        mac = $nics[0].MacAddress.ToUpperInvariant(); address = "192.168.$PrivateSubnet.2"; gateway = $gateway
        ca_sha256 = $digest; installer_sha256 = $releaseHash
    }
    [IO.File]::WriteAllText($localConfig, ($config | ConvertTo-Json), $utf8)
    $repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
    $files = [ordered]@{
        'ca.crt' = $localCert
        $releaseName = $package.FullName
        ($releaseName + '.sha256') = $sidecar.FullName
        'test-install-vm.ps1' = Join-Path $repo 'packaging\test-install-vm.ps1'
        'Set-RelayEndpoint.ps1' = Join-Path $PSScriptRoot 'Set-RelayEndpoint.ps1'
        'Start-GuiMeasurement.ps1' = Join-Path $PSScriptRoot 'Start-GuiMeasurement.ps1'
        'desktop-probe.ps1' = Join-Path $repo 'scripts\desktop-probe.ps1'
        'DesktopProbe.cs' = Join-Path $repo 'scripts\DesktopProbe.cs'
        'Initialize-GuestLab.ps1' = Join-Path $PSScriptRoot 'Initialize-GuestLab.ps1'
        'Start-GuestLab.cmd' = Join-Path $PSScriptRoot 'Start-GuestLab.cmd'
        'lab-config.json' = $localConfig
    }
    if ($AudioDriverArchive) {
        $audio = Get-Item -LiteralPath $AudioDriverArchive
        if ((Get-FileHash -LiteralPath $audio.FullName).Hash -ne 'BC44E8974191A5A2427D6C979E2DAB08DBB09925F3F435DFA2F0BA3E45B6EB90') {
            throw 'VB-CABLE Pack 46 does not match the verified archive.'
        }
        $files['VBCABLE_Driver_Pack46.zip'] = $audio.FullName
    }
    $transfers = @(foreach ($entry in $files.GetEnumerator()) {
        [pscustomobject]@{ Source = Get-Item -LiteralPath $entry.Value; Destination = Join-Path $stage $entry.Key }
    })
    $transfers += [pscustomobject]@{ Source = Get-Item -LiteralPath $files['Start-GuestLab.cmd']; Destination = $desktop }

    Set-StageStep 'clean-checkpoint'
    $checkpoints = @(Get-VMSnapshot -VM $vm | Where-Object Name -eq 'DeskStream-Clean')
    if ($checkpoints.Count -eq 0) {
        Checkpoint-VM -VM $vm -SnapshotName 'DeskStream-Clean'
        $checkpoints = @(Get-VMSnapshot -VM $vm | Where-Object Name -eq 'DeskStream-Clean')
    }
    if ($checkpoints.Count -ne 1) { throw 'Could not identify one clean checkpoint.' }
    $receipt.checkpoint_id = $checkpoints[0].Id.ToString()
    if (-not $service.Enabled) {
        Set-StageStep 'enable-file-copy'
        $restoreService = $true
        Enable-VMIntegrationService -VMIntegrationService $service -Confirm:$false
    }
    foreach ($item in $transfers) {
        Set-StageStep "copy $($item.Destination) ($($item.Source.Length) bytes)"
        $copy = @{
            VM = $vm; FileSource = 'Host'; SourcePath = $item.Source.FullName; DestinationPath = $item.Destination
            CreateFullPath = $true; Force = $true; Confirm = $false; ErrorAction = 'Stop'
        }
        # Only the small first certificate probes startup of vmicguestinterface. Do not retry large transfers.
        for ($attempt = 1; ; $attempt++) {
            try { Copy-VMFile @copy; break } catch {
                if ($item.Source.FullName -ne $localCert -or $attempt -ge 4) { throw }
                Start-Sleep -Seconds 1
            }
        }
        $receipt.copies.Add([ordered]@{ destination = $item.Destination; bytes = $item.Source.Length })
    }
    $receipt.status = 'complete'
    $receipt.step = 'desktop-launcher-copied'
} catch {
    $receipt.status = 'failed'
    $receipt.error = $_.Exception.Message
    throw
} finally {
    try {
        if ($restoreService) {
            Disable-VMIntegrationService -VMIntegrationService $service -Confirm:$false
            $current = @(Get-VMIntegrationService -VM $vm | Where-Object Id -eq $componentId)
            if ($current.Count -ne 1 -or $current[0].Enabled) { throw 'Guest Service Interface did not return to its original disabled state.' }
        }
        if ($null -ne $receipt.service_originally_enabled) { $receipt.service_restored = $true }
    } catch {
        $receipt.status = 'failed'
        $receipt.service_restored = $false
        $receipt.error = (@($receipt.error, $_.Exception.Message) | Where-Object { $_ }) -join ' / '
        throw
    } finally {
        if ($acquired) { $lock.ReleaseMutex() }
        $lock.Dispose()
        $receipt.finished_utc = [DateTime]::UtcNow.ToString('o')
        Save-Progress
    }
}
Get-Item -LiteralPath $receiptFile
