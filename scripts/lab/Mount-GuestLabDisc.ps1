# Attach the lab data DVD to the running guest and verify the host-side DVD inventory.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][guid]$VMId,
    [Parameter(Mandatory)][string]$IsoPath,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$Sha256,
    [Parameter(Mandatory)][string]$ReceiptPath
)
$ErrorActionPreference = 'Stop'
$receipt = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($ReceiptPath)
if (Test-Path -LiteralPath $receipt) { throw 'Supply a fresh receipt filename for this mount attempt.' }
$record = [ordered]@{ vm_id=$VMId.ToString(); status='failed'; iso_path=$null; sha256=$null; action=$null; error=$null }
$mutex = [Threading.Mutex]::new($false, "Global\DeskStream-MountGuestDisc-$VMId")
$locked = $false
try {
    try { $locked = $mutex.WaitOne(0) } catch [Threading.AbandonedMutexException] { $locked = $true }
    if (!$locked) { throw 'Another mount attempt is active for this VM.' }
    $vm = Get-VM -Id $VMId
    if ($vm.Id -ne $VMId -or $vm.Name -cne 'DeskStream-Win11-Test' -or $vm.Generation -ne 2 -or
        $vm.Notes -cne 'DeskStream local Windows guest test lab (v1)' -or $vm.State -ne 'Running') {
        throw 'Expected the running generation 2 DeskStream lab VM with the supplied ID.'
    }
    $disc = Get-Item -LiteralPath $IsoPath
    if ($disc -isnot [IO.FileInfo] -or $disc.Extension -ine '.iso') { throw 'Expected a local ISO file.' }
    $record.iso_path = $disc.FullName
    $record.sha256 = (Get-FileHash -LiteralPath $disc.FullName -Algorithm SHA256).Hash
    if ($record.sha256 -ine $Sha256) { throw 'The ISO SHA-256 differs from the verified build.' }

    $drives = @(Get-VMDvdDrive -VM $vm)
    if ($drives | Where-Object Path -eq $disc.FullName) {
        $record.action = 'already-attached'
    } else {
        $empty = $drives | Where-Object {
            $_.ControllerType -eq 'SCSI' -and $_.DvdMediaType -eq 'None' -and !$_.Path
        } | Select-Object -First 1
        if ($empty) {
            Set-VMDvdDrive -VMDvdDrive $empty -Path $disc.FullName
            $record.action = 'filled-empty-drive'
        } else {
            # Generation 2 provides SCSI DVD drives. Hyper-V chooses an unused location.
            Add-VMDvdDrive -VM $vm -Path $disc.FullName
            $record.action = 'added-drive'
        }
    }
    $attached = Get-VMDvdDrive -VM $vm | Where-Object {
        $_.VMId -eq $VMId -and $_.DvdMediaType -eq 'ISO' -and $_.Path -eq $disc.FullName
    } | Select-Object -First 1
    if (!$attached) { throw 'The Hyper-V DVD inventory did not report the requested ISO.' }
    $record.controller = $attached.ControllerNumber
    $record.location = $attached.ControllerLocation
    $record.status = 'complete'
} catch {
    $record.error = $_.Exception.Message
    throw
} finally {
    if ($locked) { $mutex.ReleaseMutex() }
    $mutex.Dispose()
    $record.finished_utc = [DateTime]::UtcNow.ToString('o')
    $temp = $receipt + '.' + [guid]::NewGuid().ToString('N') + '.tmp'
    try {
        [IO.File]::WriteAllText($temp, ($record | ConvertTo-Json), [Text.UTF8Encoding]::new($false))
        [IO.File]::Move($temp, $receipt)
    } finally { if ([IO.File]::Exists($temp)) { [IO.File]::Delete($temp) } }
}
Get-Item -LiteralPath $receipt
