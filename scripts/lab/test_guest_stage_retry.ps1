# Exercise two failures before any Hyper-V changes. Each attempt must retain its own diagnosis.
$ErrorActionPreference = 'Stop'
$work = New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString('N')))
$vmId = [guid]::NewGuid()
function Get-VM { throw 'simulated VM lookup failure' }
try {
    foreach ($attempt in 1..2) {
        $failure = $null
        try {
            & "$PSScriptRoot/Send-GuestLab.ps1" -VMId $vmId -Installer 'unused.exe' -CertificatePath 'unused.crt' -CertificateSha256 ('0' * 64) -ReceiptPath $work.FullName
        } catch { $failure = $_.Exception.Message }
        if ($failure -ne 'simulated VM lookup failure') { throw "Attempt $attempt returned '$failure'." }
    }
    $receipts = @(Get-ChildItem -LiteralPath $work.FullName -File -Filter '*.json')
    if ($receipts.Count -ne 2) { throw 'Each failed attempt needs a separate receipt.' }
    foreach ($item in $receipts) {
        $receipt = Get-Content -Raw -LiteralPath $item.FullName | ConvertFrom-Json
        if ($receipt.vm_id -ne $vmId.ToString() -or $receipt.status -ne 'failed' -or $receipt.error -ne 'simulated VM lookup failure') {
            throw 'A previous receipt was lost or replaced.'
        }
    }
} finally {
    foreach ($item in (Get-ChildItem -LiteralPath $work.FullName -File)) { Remove-Item -LiteralPath $item.FullName }
    [IO.Directory]::Delete($work.FullName)
}
'Repeated staging attempts preserve both receipts.'
