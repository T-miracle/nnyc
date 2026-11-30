# Exercise repair and ownership decisions without installing a service or changing a display.
$ErrorActionPreference = 'Stop'
function Get-TestFunction([string]$Script, [string]$Name) {
    $errors = $null
    $tokens = $null
    $ast = [Management.Automation.Language.Parser]::ParseFile((Join-Path $PSScriptRoot $Script),[ref]$tokens,[ref]$errors)
    if ($errors) { throw $errors[0] }
    $function = $ast.Find({param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $Name}, $true)
    if (!$function) { throw "Missing function $Name" }
    [scriptblock]::Create($function.Extent.Text)
}
foreach ($name in 'Get-OwnedTask','Test-PresentHead','Remove-OwnedDevice') { . (Get-TestFunction 'privacy-display.ps1' $name) }
. (Get-TestFunction 'lock-console.ps1' 'Test-OwnedConfiguration')
. (Get-TestFunction 'lock-console.ps1' 'Remove-Provider')
$root = $PSScriptRoot
$installer = Get-Content -LiteralPath (Join-Path $root 'DeskStream.iss') -Raw
$build = Get-Content -LiteralPath (Join-Path $root 'build.ps1') -Raw
$cleanup = Get-Content -LiteralPath (Join-Path $root 'lock-console.ps1') -Raw
if ($installer -match "ProvisionComponent\('lock-console\.ps1'" -or
    $build -match 'tightvnc|LockMedia|LockSource' -or
    $installer -match 'LockMedia|LockSource|tightvnc.*\.msi' -or
    $cleanup -match 'InstallHost|InstallProduct|Invoke-WebRequest|Start-Service|Restart-Service') {
    throw 'An external lock service can still be installed or started.'
}
$clientSource = Join-Path $root '..\crates\client\src'
if (Get-ChildItem -LiteralPath $clientSource -Recurse -File -Filter '*.rs' |
    Select-String -Pattern 'tvnserver|TightVNC|\b5998\b|\bmod rfb\b') {
    throw 'The Windows client still references the retired local VNC backend.'
}
$product = 'test-pinned-product'
$receipt = 'test-receipt'
$registration = 'test-registration'
$providerKey = 'test-config'
$enrollment = @{Product=$product; Owner='S-1-5-21-1-2-3-1001'; Pairing=[byte[]]@(1)}
$package = @{DisplayVersion='2.8.91'}
$config = @{RfbPort=5998; LoopbackOnly=1; UseVncAuthentication=1; AcceptHttpConnections=0}
if (!(Test-OwnedConfiguration $enrollment $package $config)) { throw 'Expected registered legacy installation.' }
foreach ($changed in @(@{}, @{Product='other'}, @{Product=$product;Owner=$enrollment.Owner})) {
    if (Test-OwnedConfiguration $changed $package $config) { throw 'Accepted an unrelated console.' }
}
if ((Test-OwnedConfiguration $enrollment @{DisplayVersion='other'} $config) -or
    (Test-OwnedConfiguration $enrollment $package @{RfbPort=5900; LoopbackOnly=0})) {
    throw 'Accepted a changed console.'
}
# Test the entry point with an independently installed service and no DeskStream receipt.
function Test-Path { param($LiteralPath) return $LiteralPath -ne $receipt }
function Get-ItemProperty { throw 'A fresh host must not inspect another product.' }
function Start-Process { throw 'A fresh host must not uninstall another product.' }
Remove-Provider

# Display-driver fixtures share the existing mock receipt.
function Test-Path { param($LiteralPath) return $LiteralPath -eq $receipt }
function Get-ItemProperty { [pscustomobject]@{Owner='test-owner'; DeviceInstance='ROOT\DISPLAY\0001'} }

$instancePattern = '^ROOT\\DISPLAY\\[0-9A-F]{4}$'
$taskName = 'test-task'
$shell = 'test-shell'
$restoreArgs = 'test-restore'
$script:task = $null
function Get-ScheduledTask { $script:task }
function Get-VendorDevices { 'ROOT\DISPLAY\0002' }
function Remove-Item { param($LiteralPath) if ($LiteralPath -ne $receipt) { throw 'Unexpected removal' } }
$service = 'must-never-invoke-an-executable'
Remove-OwnedDevice
$script:task = [pscustomobject]@{Actions=@([pscustomobject]@{Execute='other';Arguments='other'})}
$denied = $false
try { Get-OwnedTask } catch { $denied = $_.Exception.Message -match 'separately managed' }
if (!$denied) { throw 'Independent scheduled task was accepted.' }
function Get-CimInstance { [pscustomobject]@{DeviceID='DISPLAY\TEST\1';Present=$true} }
function Get-PnpDeviceProperty { param($InstanceId) [pscustomobject]@{Data=$(if ($InstanceId -eq 'DISPLAY\TEST\1') { 'ROOT\DISPLAY\0001' } else { 'HTREE\ROOT\0' })} }
if (!(Test-PresentHead 'ROOT\DISPLAY\0001') -or (Test-PresentHead 'ROOT\DISPLAY\0002')) { throw 'Incorrect monitor ancestry.' }
Write-Output 'PASS: no external lock service installation, legacy ownership, independent installations, exact display removal, unrelated task, virtual monitor ancestry.'
