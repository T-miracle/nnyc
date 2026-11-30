# Called by the elevated installer for its own fixed installation directory.
param([Parameter(Mandatory)][ValidateSet('Pause','Enable','Remove','Resume')][string]$Action)
$ErrorActionPreference = 'Stop'
$name = 'DeskStreamHost'
$programFiles64 = if ($env:ProgramW6432) { $env:ProgramW6432 } else { [Environment]::GetFolderPath('ProgramFiles') }
$binary = Join-Path $programFiles64 'DeskStream\desk-service.exe'
$quotedBinary = '"' + $binary + '"'
$service = Get-Service -Name $name -ErrorAction SilentlyContinue
if ($service) {
    $registered = (Get-ItemProperty -LiteralPath "HKLM:\SYSTEM\CurrentControlSet\Services\$name").ImagePath
    if ($registered -ne $quotedBinary) { throw 'The service name already belongs to a different installation.' }
}
if ($Action -eq 'Pause' -or $Action -eq 'Remove') {
    if (!$service) { exit 0 }
    $wasRunning = $service.Status -ne 'Stopped'
    if ($wasRunning) {
        $service.Stop()
        $service.WaitForStatus('Stopped', [TimeSpan]::FromSeconds(20))
    }
    if ($Action -eq 'Remove') {
        & "$env:SystemRoot\System32\sc.exe" delete $name
        if ($LASTEXITCODE -ne 0) { throw "Service removal failed ($LASTEXITCODE)" }
    }
    if ($Action -eq 'Pause' -and $wasRunning) { exit 10 }
    exit 0
}
if ($Action -eq 'Enable') {
    if (!(Test-Path -LiteralPath $binary -PathType Leaf)) { throw 'Installed service executable is missing.' }
    if (!$service) {
        $details = @{
            Name = $name
            BinaryPathName = $quotedBinary
            DisplayName = 'NN远程 Host'
            StartupType = 'Automatic'
            Description = 'Runs the NN远程 Windows console component and the owner-enabled desktop host.'
        }
        New-Service @details | Out-Null
    } else {
        Set-Service -Name $name -StartupType Automatic -DisplayName 'NN远程 Host' -Description 'Runs the NN远程 Windows console component and the owner-enabled desktop host.'
    }
}
if ($Action -eq 'Enable' -or $service) {
    Start-Service -Name $name
    (Get-Service -Name $name).WaitForStatus('Running', [TimeSpan]::FromSeconds(20))
}
