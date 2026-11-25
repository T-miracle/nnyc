# Offline controls for the Hyper-V thumbnail format. All three CIM commands are test doubles.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$id = [guid]::NewGuid()
function Get-VM {
    [pscustomobject]@{Name='DeskStream-Win11-Test'; VMId=$id; Generation=2; State='Running'; Notes='DeskStream local Windows guest test lab (v1)'}
}
function Get-CimInstance {
    param($Namespace,$ClassName,$Filter)
    if ($ClassName -eq 'Msvm_ComputerSystem') { [pscustomobject]@{ElementName='DeskStream-Win11-Test'} }
    else { [pscustomobject]@{Kind='TestService'} }
}
function Get-CimAssociatedInstance {
    [pscustomobject]@{VirtualSystemType='Microsoft:Hyper-V:System:Realized'; VirtualSystemIdentifier=$id.ToString()}
}
function Invoke-CimMethod { [pscustomobject]@{ReturnValue=0;ImageData=$payload} }

foreach ($format in @('plain','octet-string','invalid-length')) {
    $offset = if ($format -eq 'plain') { 0 } else { 4 }
    $payload = New-Object byte[] (1024*768*2 + $offset)
    if ($format -eq 'octet-string') { $payload[1]=0x18; $payload[3]=4 }
    $payload[$offset+1] = 248   # red at top left
    $payload[$offset+2*767*1024] = 31   # blue at bottom left
    $path = Join-Path $env:TEMP ('deskstream-preview-' + [guid]::NewGuid().ToString('N') + '.bmp')
    try {
        if ($format -eq 'invalid-length') {
            $rejected = $false
            try { & "$PSScriptRoot/Save-GuestSetupPreview.ps1" $path }
            catch { if ($_.Exception.Message -notmatch 'length prefix') { throw }; $rejected = $true }
            if (!$rejected -or (Test-Path -LiteralPath $path)) { throw 'Invalid prefix was accepted.' }
            continue
        }
        $report = & "$PSScriptRoot/Save-GuestSetupPreview.ps1" $path
        if ($report.VMId -ne $id -or (Get-Item -LiteralPath $path).Length -ne (66+1024*768*2)) {
            throw 'Invalid image size or VM identity.'
        }
        $bmp = [Drawing.Bitmap]::new($path)
        try {
            if ($bmp.GetPixel(0,0).R -ne 255 -or $bmp.GetPixel(0,767).B -ne 255) {
                throw "Invalid pixel offset, row order or color masks with $format."
            }
        } finally { $bmp.Dispose() }
    } finally { if ([IO.File]::Exists($path)) { [IO.File]::Delete($path) } }
}
'Hyper-V setup preview format controls passed.'
