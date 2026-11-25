# Exercise the production projection with in-memory reports; no Hyper-V or credential prompt.
$ErrorActionPreference='Stop'
$file=Join-Path $PSScriptRoot 'Read-GuestRetestState.ps1'
$tokens=$null
$errors=$null
$ast=[Management.Automation.Language.Parser]::ParseFile($file,[ref]$tokens,[ref]$errors)
if ($errors.Count) { throw 'Unexpected PowerShell syntax error.' }
$function=$ast.Find({param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -ceq 'Select-DeskEvidence'},$true)
if (!$function) { throw 'Production projection missing.' }
. ([scriptblock]::Create($function.Extent.Text))
$doc=@'
{"format":1,"kind":"guest-local-media-diagnostic","media":[{"ready":true,"forced_software":true,"ready_ms":10,"offer_ms":20,"offers":1,"encoder":"x264enc","capture_source":"gdiscreencapsrc","ice":{"host":1,"relay":2,"unlisted":"SECRET"},"errors":{"missing-component":2,"SECRET":9},"encoder_probe_failures":{"mfh264enc":"graphics-device","x264enc":"SECRET"},"payload":"SECRET"},{"forced_software":false,"ready":"true","ready_ms":"SECRET","encoder":"SECRET","capture_source":"SECRET","errors":{"unclassified":"SECRET"}}]}
'@ | ConvertFrom-Json
$report=Select-DeskEvidence $doc 'diagnostic'
$a,$b=$report.media
if ($report.media.Count -ne 2 -or !$a.ready -or !$a.forced_software -or $a.ready_ms -ne 10 -or $a.offer_ms -ne 20 -or
    $a.ice.host -ne 1 -or $a.ice.relay -ne 2 -or $a.encoder -cne 'x264enc' -or $a.source -cne 'gdiscreencapsrc' -or
    $a.errors['missing-component'] -ne 2 -or $a.encoder_probe_failures.mfh264enc -cne 'graphics-device' -or
    $null -ne $b.ready -or $null -ne $b.encoder -or $null -ne $b.ready_ms -or
    ($report | ConvertTo-Json -Depth 8) -match 'SECRET') { throw 'Media projection mismatch.' }
$doc='{"status":"failed","options_verified":false,"admin":{"verified_version":"0.1.2","error":"SECRET","service_restored":true},"error":"SECRET"}' | ConvertFrom-Json
$result=Select-DeskEvidence $doc 'retest'
if ($result.status -cne 'failed' -or !$result.service_restored -or $result.options_verified -ne $false -or
    $result.error_category -cne 'other' -or $result.admin_error_category -cne 'other' -or
    $result.verified_version -cne '0.1.2' -or ($result | ConvertTo-Json) -match 'SECRET') { throw 'Retest projection mismatch.' }
$cases = @{
    'The installer or its checksum differs from the pinned release.'='package-integrity'
    'Could not verify service restoration.'='service-restoration'
    'Expected the installed automatic DeskStreamHost service in Program Files.'='service-identity'
    'An installed or unidentified media worker is active.'='client-in-use'
    'Installer phase exited 1 before measurement setup.'='upgrade-exit'
    'Expected the enrolled, idle guest with hosting enabled.'='idle-profile'
    'Enrolled profile or saved software/relay settings could not be verified.'='console-settings'
    'Measurement GUI exited with 1.'='gui-start'
    'The operation was canceled by the user.'='cancelled'
}
foreach ($entry in $cases.GetEnumerator()) {
    $doc.error=$entry.Key; $doc.admin.error=$entry.Key
    $result=Select-DeskEvidence $doc 'retest'
    if ($result.error_category -cne $entry.Value -or $result.admin_error_category -cne $entry.Value) { throw 'Retest error category mismatch.' }
}
try { $null=Select-DeskEvidence ([pscustomobject]@{format=1;kind='unexpected'}) 'diagnostic';throw 'Unexpected success.' }
catch { if ($_.Exception.Message -ne 'Unknown media report.') { throw } }
'Guest retest state projections and PowerShell syntax passed.'
