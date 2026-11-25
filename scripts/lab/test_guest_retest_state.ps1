# Exercise the production receipt reader and diagnostic projection without Hyper-V or credentials.
$ErrorActionPreference='Stop'
$file=Join-Path $PSScriptRoot 'Read-GuestRetestState.ps1'
$tokens=$null
$errors=$null
$ast=[Management.Automation.Language.Parser]::ParseFile($file,[ref]$tokens,[ref]$errors)
if ($errors.Count) { throw 'Unexpected PowerShell syntax error.' }
$reader=$ast.Find({param($node)
    $node -is [Management.Automation.Language.AssignmentStatementAst] -and $node.Left.Extent.Text -ceq '$record'
},$false)
if (!$reader) { throw 'Production disk receipt reader missing.' }
# Use character codes to keep this test script loadable on a legacy ANSI PowerShell host.
$folderName='DeskStream-'+[char]0x4E32+[char]0x6D41+'-'+[guid]::NewGuid().ToString('N')
$folder=[IO.Directory]::CreateDirectory((Join-Path ([IO.Path]::GetTempPath()) $folderName))
$DiskReceipt=Join-Path $folder.FullName 'test-disk.json'
try {
    $vhdPath=Join-Path $folder.FullName 'exchange.vhdx'
    $fixture=@{vhd_path=$vhdPath} | ConvertTo-Json -Compress
    [IO.File]::WriteAllText($DiskReceipt,$fixture,[Text.UTF8Encoding]::new($false))
    . ([scriptblock]::Create($reader.Extent.Text))
    if ($record.vhd_path -cne $vhdPath) { throw 'The disk receipt reader changed the Unicode VHD path.' }
} finally {
    [IO.File]::Delete($DiskReceipt)
    [IO.Directory]::Delete($folder.FullName)
}
$function=$ast.Find({param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -ceq 'Select-DeskEvidence'},$true)
if (!$function) { throw 'Production projection missing.' }
. ([scriptblock]::Create($function.Extent.Text))
$doc=@'
{"format":1,"kind":"guest-local-media-diagnostic","media":[{"ready":true,"forced_software":true,"ready_ms":10,"offer_ms":20,"elapsed_ms":1200,"stderr_lines":3,"invalid_lines":0,"offers":1,"encoder":"x264enc","capture_source":"gdiscreencapsrc","ice":{"host":1,"relay":2,"unlisted":"SECRET"},"errors":{"missing-component":2,"SECRET":9},"encoder_probe_failures":{"mfh264enc":"graphics-device","x264enc":"SECRET"},"payload":"SECRET"},{"forced_software":false,"ready":"true","ready_ms":"SECRET","encoder":"SECRET","capture_source":"SECRET","errors":{"unclassified":"SECRET"}}]}
'@ | ConvertFrom-Json
$report=Select-DeskEvidence $doc 'diagnostic'
$a,$b=$report.media
if ($report.media.Count -ne 2 -or !$a.ready -or !$a.forced_software -or $a.ready_ms -ne 10 -or $a.offer_ms -ne 20 -or
    $a.elapsed_ms -ne 1200 -or $a.stderr_lines -ne 3 -or $a.invalid_lines -ne 0 -or $a.ice.host -ne 1 -or $a.ice.relay -ne 2 -or $a.encoder -cne 'x264enc' -or $a.source -cne 'gdiscreencapsrc' -or
    $a.errors['missing-component'] -ne 2 -or $a.encoder_probe_failures.mfh264enc -cne 'graphics-device' -or
    $null -ne $b.ready -or $null -ne $b.encoder -or $null -ne $b.ready_ms -or
    ($report | ConvertTo-Json -Depth 8) -match 'SECRET') { throw 'Media projection mismatch.' }
# In Windows PowerShell a function with no pipeline output can serialize as {}.
$wire=$report | ConvertTo-Json -Depth 9 -Compress | ConvertFrom-Json
if ($null -ne $wire.media[1].encoder -or $null -ne $wire.media[1].ready_ms -or
    $null -ne $wire.media[1].ready -or $null -ne $wire.media[1].ice.host -or
    $wire.media[1].forced_software -isnot [bool] -or $wire.media[1].forced_software -ne $false -or
    $null -eq $wire.media[0].invalid_lines -or $wire.media[0].invalid_lines -ne 0) {
    throw 'Media JSON null, zero, or false was lost on the wire.'
}
$wire=(Select-DeskEvidence ([pscustomobject]@{admin=@{}}) 'retest') | ConvertTo-Json -Depth 9 -Compress | ConvertFrom-Json
foreach ($key in 'status','options_verified','verified_version','service_restored','error_category','admin_error_category') {
    if (!$wire.PSObject.Properties[$key] -or $null -ne $wire.$key) {throw "Retest JSON did not contain null for $key."}
}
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
    'The installed console returned invalid JSON.'='console-json'
    'Invalid object passed in, member name expected. PRIVATE'='console-json'
    ((-join [char[]]@(0x4f20,0x5165,0x7684,0x5bf9,0x8c61,0x65e0,0x6548))+' PRIVATE')='console-json'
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
'Guest retest receipt, state projections and PowerShell syntax passed.'
