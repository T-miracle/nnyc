param(
    [Parameter(Mandatory)][string]$Report,
    [Parameter(Mandatory)][string]$Session,
    [int]$ExpectedWidth = 1920,
    [int]$ExpectedHeight = 1080,
    [int]$MaxStartupPictureMs = 2000
)
$ErrorActionPreference = 'Stop'
# Time the real viewer's first ordinary desktop through the primary-resolution handoff.
# This is a startup regression signal, not a steady-state FPS test for static desktops.
$rows = @(Get-Content -LiteralPath $Report | ForEach-Object { $_ | ConvertFrom-Json } |
    Where-Object { $_.entry -eq 'gui' -and $_.session -eq $Session -and $_.desktop_state -eq 'interactive' })
if ($rows.Count -eq 0) { throw 'No ordinary desktop samples in the selected session.' }
$first = $rows[0]
$primary = $rows | Where-Object { $_.frames -gt 0 -and $_.width -eq $ExpectedWidth -and $_.height -eq $ExpectedHeight } | Select-Object -First 1
if ($null -eq $primary) { throw 'FAIL: the primary-resolution desktop never arrived.' }
$elapsed = [long]$primary.at_ms - [long]$first.at_ms
$startup = @($rows | Where-Object { $_.at_ms -lt $primary.at_ms })
$result = [pscustomobject]@{
    session = $Session
    first_desktop_at_ms = [long]$first.at_ms
    primary_desktop_at_ms = [long]$primary.at_ms
    startup_picture_ms = $elapsed
    startup_samples = $startup.Count
    startup_fps_average = if ($startup.Count) { ($startup | Measure-Object fps -Average).Average } else { $null }
    maximum_startup_picture_ms = $MaxStartupPictureMs
    result = if ($elapsed -le $MaxStartupPictureMs) { 'PASS' } else { 'FAIL' }
}
$result | ConvertTo-Json
if ($elapsed -gt $MaxStartupPictureMs) { throw "FAIL: low-resolution startup picture lasted $elapsed ms." }
