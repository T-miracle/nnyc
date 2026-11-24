# Start the installed foreground GUI with a fresh read-only measurement log.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('Viewer','Guest')][string]$Role,
    [string]$AppDirectory = (Join-Path $env:ProgramFiles 'DeskStream')
)
$ErrorActionPreference = 'Stop'
$client = (Resolve-Path -LiteralPath (Join-Path $AppDirectory 'desk-client.exe')).Path
$root = Join-Path $env:LOCALAPPDATA 'DeskStream-Lab'
if ($Role -eq 'Guest') {
    $system = Get-CimInstance Win32_ComputerSystem
    if ($system.Manufacturer -ne 'Microsoft Corporation' -or $system.Model -ne 'Virtual Machine') {
        throw 'The captured endpoint must be the Windows Hyper-V guest.'
    }
    # Use the normal installed profile so that the guest service can find the enrolled user.
    $profileArgs = @()
} else {
    # This fresh configuration starts with remote hosting disabled.
    $viewer = Join-Path $root 'viewer'
    $profileArgs = @('--viewer-only', '--profile', ('"' + $viewer + '"'))
}
$dir = Join-Path $root 'reports'
New-Item -ItemType Directory -Path $dir -Force | Out-Null
$report = Join-Path $dir ("{0}-{1}-{2}.jsonl" -f $Role,(Get-Date -Format 'yyyyMMdd-HHmmss'),[guid]::NewGuid().ToString('N').Substring(0,8))
$arguments = $profileArgs + @('--session-report', ('"' + $report + '"'))
$process = Start-Process -FilePath $client -ArgumentList $arguments -PassThru
for ($i = 0; $i -lt 100; $i++) {
    if ($process.HasExited) { throw "Measurement GUI exited with $($process.ExitCode). Close the existing client for this profile before retrying." }
    if (Test-Path -LiteralPath $report) { return [pscustomobject]@{Role=$Role; Pid=$process.Id; Report=$report} }
    Start-Sleep -Milliseconds 100
}
throw 'Client started but did not create the report within 10 seconds.'
