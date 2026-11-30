param(
    [Parameter(Mandatory)][string]$Report,
    [Parameter(Mandatory)][string]$Session,
    [ValidateSet('locked', 'secure_desktop', 'sign_in')][string]$State = 'locked',
    [long]$FromAtMs = 0,
    [string]$RecoverySession,
    [int]$FirstPictureSeconds = 10,
    [int]$MaxBlankSeconds = 5,
    [switch]$RequireUnlock
)
$ErrorActionPreference = 'Stop'
# Consume metadata emitted by the real viewer; never capture pixels or input.
$all = @(Get-Content -LiteralPath $Report | ForEach-Object {
    $row = $_ | ConvertFrom-Json
    if ($row.entry -eq 'gui') { $row }
})
$rows = @($all | Where-Object session -eq $Session)
$locked = @($rows | Where-Object { $_.desktop_state -eq $State -and $_.at_ms -ge $FromAtMs })
if ($locked.Count -eq 0) { throw "No observed Windows $State in this session." }
$start = [long]$locked[0].at_ms
$prior = $rows | Where-Object { $_.at_ms -lt $start } | Select-Object -Last 1
if ($FromAtMs -gt 0 -and $null -ne $prior -and $prior.desktop_state -eq $State) {
    throw 'FAIL: FromAtMs cuts into an existing native-desktop visit; include its first state sample.'
}
# Verify one native-desktop visit, not later UAC/lock visits separated by a normal desktop.
$firstReturn = $rows | Where-Object { $_.at_ms -gt $start -and $_.desktop_state -eq 'interactive' } | Select-Object -First 1
if ($null -ne $firstReturn) { $locked = @($locked | Where-Object { $_.at_ms -lt $firstReturn.at_ms }) }
if (@($locked | Where-Object { -not $_.secure -or $_.control_ready }).Count -gt 0) {
    throw 'FAIL: ordinary desktop input was enabled during the native console stage.'
}
$painted = @($locked | Where-Object { $_.lock_picture_presented -and $_.lock_painted_frames -gt 0 })
if ($painted.Count -eq 0) { throw 'FAIL: the locked session never displayed a native login picture.' }
$firstMs = [long]$painted[0].at_ms - $start
if ($firstMs -gt $FirstPictureSeconds * 1000) {
    throw "FAIL: login picture appeared after $firstMs ms (limit $($FirstPictureSeconds * 1000) ms)."
}
$blankSince = $null
$lastPaintAt = [long]$painted[0].at_ms
$paintCount = [long]$painted[0].lock_painted_frames
foreach ($row in $locked) {
    if ([long]$row.at_ms -lt [long]$painted[0].at_ms) { continue }
    # Settle the whole blank interval before a recovered picture resets it.
    if ($null -ne $blankSince -and [long]$row.at_ms - $blankSince -gt $MaxBlankSeconds * 1000) {
        throw 'FAIL: native picture disappeared while Windows remained locked.'
    }
    if ($row.lock_picture_presented) { $blankSince = $null }
    elseif ($null -eq $blankSince) { $blankSince = [long]$row.at_ms }
    # Static scenes still receive the native component's one-second heartbeat.
    if ([long]$row.at_ms - $lastPaintAt -gt $MaxBlankSeconds * 1000) {
        throw 'FAIL: the visible login picture stopped receiving paint receipts.'
    }
    if ([long]$row.lock_painted_frames -gt $paintCount) {
        $lastPaintAt = [long]$row.at_ms
        $paintCount = [long]$row.lock_painted_frames
    }
}
if (-not $RecoverySession) { $RecoverySession = $Session }
# Boot handoff changes the transport session; recovery must still belong to the same device.
$peer = $locked[0].peer
$recoveryRows = @($all | Where-Object {
    $_.session -eq $RecoverySession -and $_.peer -eq $peer -and
    $_.at_ms -gt $locked[-1].at_ms
})
$desktopStart = $recoveryRows | Where-Object desktop_state -eq 'interactive' | Select-Object -First 1
$desktopEnd = $recoveryRows | Where-Object { $null -ne $desktopStart -and $_.at_ms -gt $desktopStart.at_ms -and $_.desktop_state -ne 'interactive' } | Select-Object -First 1
$recovered = @($recoveryRows | Where-Object {
    $null -ne $desktopStart -and $_.at_ms -ge $desktopStart.at_ms -and
    ($null -eq $desktopEnd -or $_.at_ms -lt $desktopEnd.at_ms) -and
    $_.desktop_state -eq 'interactive' -and $_.control_ready
})
if ($null -ne $blankSince -and $recovered.Count -gt 0 -and [long]$recovered[0].at_ms - $blankSince -gt $MaxBlankSeconds * 1000) {
    throw 'FAIL: the native picture was blank until unlock.'
}
if ($RequireUnlock -and ($recovered.Count -lt 2 -or $recovered[-1].frames -le $recovered[0].frames)) {
    throw 'FAIL: no continuing normal desktop frames after the native console stage.'
}
[pscustomobject]@{
    result = 'PASS'; session = $Session; state = $State; first_picture_ms = $firstMs
    native_start_at_ms = $start; native_end_at_ms = [long]$locked[-1].at_ms
    locked_samples = $locked.Count; painted_frames = $locked[-1].lock_painted_frames
    recovery_session = $RecoverySession
    desktop_recovered = $recovered.Count -ge 2 -and $recovered[-1].frames -gt $recovered[0].frames
    same_session_desktop_recovered = $RecoverySession -eq $Session -and $recovered.Count -ge 2 -and $recovered[-1].frames -gt $recovered[0].frames
} | ConvertTo-Json
