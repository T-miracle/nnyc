# Copy evidence from the named guest using Hyper-V PowerShell Direct after closing the guest GUI.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][pscredential]$GuestCredential,
    [Parameter(Mandatory)][ValidatePattern('^Guest-[0-9]{8}-[0-9]{6}-[0-9a-f]{8}\.jsonl$')][string]$ReportName,
    [Parameter(Mandatory)][string]$OutputDirectory
)
$ErrorActionPreference = 'Stop'
$vm = Get-VM -Name 'DeskStream-Win11-Test'
if ($vm.State -ne 'Running' -or $vm.Generation -ne 2 -or $vm.Notes -ne 'DeskStream local Windows guest test lab (v1)') {
    throw 'Expected the running Gen2 DeskStream lab VM.'
}
$out = (New-Item -ItemType Directory -Path $OutputDirectory -Force).FullName
$path = Join-Path $out $ReportName
$receipt = $path + '.hyperv.json'
if ((Test-Path -LiteralPath $path) -or (Test-Path -LiteralPath $receipt)) { throw 'Choose an empty evidence destination for this report.' }
$session = New-PSSession -VMId $vm.VMId -Credential $GuestCredential
try {
    $guest = Invoke-Command -Session $session -ArgumentList $ReportName -ScriptBlock {
        param($Name)
        $ErrorActionPreference = 'Stop'
        $file = Get-Item -LiteralPath (Join-Path $env:LOCALAPPDATA "DeskStream-Lab\reports\$Name")
        if ($file.Length -le 0 -or $file.Length -gt 64MB) { throw 'Expected a nonempty GUI session report under 64 MiB.' }
        [pscustomobject]@{Path=$file.FullName; Hash=(Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash}
    }
    Copy-Item -FromSession $session -LiteralPath $guest.Path -Destination $path
    if ((Get-FileHash -LiteralPath $path).Hash -ne $guest.Hash) { throw 'Report changed during copy. Close the guest GUI before collecting.' }
    $meta = [ordered]@{source='PowerShell Direct'; vm_name=$vm.Name; vm_id=$vm.VMId.ToString(); sha256=$guest.Hash}
    [IO.File]::WriteAllText($receipt, ($meta | ConvertTo-Json), [Text.UTF8Encoding]::new($false))
    Get-Item -LiteralPath $path,$receipt | Select-Object FullName,Length
} finally { Remove-PSSession $session }
