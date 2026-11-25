# Save one Hyper-V console frame from the running lab guest.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$OutputPath)

$ErrorActionPreference = 'Stop'
$target = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputPath)
if ([IO.Path]::GetExtension($target) -ine '.bmp' -or (Test-Path -LiteralPath $target)) {
    throw 'Specify a new .bmp file in an existing directory.'
}
$vm = Get-VM -Name 'DeskStream-Win11-Test'
if ($vm.Generation -ne 2 -or $vm.State -ne 'Running' -or
    $vm.Notes -ne 'DeskStream local Windows guest test lab (v1)' -or $vm.VMId -eq [guid]::Empty) {
    throw 'Expected the running Gen2 DeskStream lab VM.'
}
$namespace = 'root\virtualization\v2'
$system = Get-CimInstance -Namespace $namespace -ClassName Msvm_ComputerSystem -Filter "Name='$($vm.VMId)'"
if (!$system -or $system.ElementName -ne $vm.Name) { throw 'The guest WMI identity did not match.' }
$settings = @(Get-CimAssociatedInstance -InputObject $system -Association Msvm_SettingsDefineState -ResultClassName Msvm_VirtualSystemSettingData |
    Where-Object { $_.VirtualSystemType -eq 'Microsoft:Hyper-V:System:Realized' -and $_.VirtualSystemIdentifier -eq $vm.VMId.ToString() })
if ($settings.Count -ne 1) { throw 'Expected exactly one current configuration for this VM ID.' }
$service = Get-CimInstance -Namespace $namespace -ClassName Msvm_VirtualSystemManagementService
# An even width makes every RGB565 row DWORD-aligned in both the Hyper-V buffer and the BMP.
$width = 1024
$height = 768
$frame = Invoke-CimMethod -InputObject $service -MethodName GetVirtualSystemThumbnailImage -Arguments @{
    TargetSystem=$settings[0]; WidthPixels=[uint16]$width; HeightPixels=[uint16]$height
}
$pixelBytes = 2 * $width * $height
if ($frame.ReturnValue -ne 0 -or $null -eq $frame.ImageData) {
    throw "Hyper-V preview failed (status $($frame.ReturnValue), image bytes $($frame.ImageData.Length))."
}
$pixels = [byte[]]$frame.ImageData
$offset = 0
if ($pixels.Length -eq ($pixelBytes + 4)) {
    # The CIM OctetString length field is a network-order uint32 including the field itself.
    $size = [Net.IPAddress]::NetworkToHostOrder([BitConverter]::ToInt32($pixels, 0))
    if ($size -ne $pixels.Length) { throw "Invalid CIM thumbnail length prefix ($size)." }
    $offset = 4
} elseif ($pixels.Length -ne $pixelBytes) {
    throw "Unexpected Hyper-V RGB565 image length ($($pixels.Length))."
}

$temporary = Join-Path ([IO.Path]::GetDirectoryName($target)) ([IO.Path]::GetRandomFileName())
$stream = [IO.File]::Open($temporary, 'CreateNew', 'Write', 'None')
try {
    $writer = [IO.BinaryWriter]::new($stream)
    try {
        # BITMAPFILEHEADER, BITMAPINFOHEADER and three BI_BITFIELDS masks. A negative
        # height preserves the source's top-to-bottom row order without copying the image.
        $writer.Write([uint16]0x4D42)
        $writer.Write([int](66 + $pixelBytes))
        $writer.Write([int]0)
        $writer.Write([int]66)
        $writer.Write([int]40)
        $writer.Write([int]$width)
        $writer.Write([int](-$height))
        $writer.Write([uint16]1)
        $writer.Write([uint16]16)
        $writer.Write([int]3)
        $writer.Write([int]$pixelBytes)
        foreach ($value in @(0, 0, 0, 0, 0xf800, 0x07e0, 0x001f)) { $writer.Write([int]$value) }
        $writer.Write($pixels, [int]$offset, [int]$pixelBytes)
    } finally { $writer.Dispose() }
    [IO.File]::Move($temporary, $target)
} finally {
    $stream.Dispose()
    if ([IO.File]::Exists($temporary)) { [IO.File]::Delete($temporary) }
}
[pscustomobject]@{VMId=$vm.VMId; Width=$width; Height=$height; Path=$target}
