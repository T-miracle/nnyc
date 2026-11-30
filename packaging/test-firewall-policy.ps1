# In-memory NetSecurity cmdlets only. This test does not read or write the machine's firewall.
$ErrorActionPreference = 'Stop'
$state = @{}
$edits = [Collections.Generic.List[string]]::new()
$mediaPath = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'DeskStream\desk-media.exe'
function Get-NetFirewallRule($PolicyStore, [switch]$All, $AssociatedNetFirewallApplicationFilter) {
    if ($AssociatedNetFirewallApplicationFilter) { return $AssociatedNetFirewallApplicationFilter.Rule }
    foreach ($rule in $state.Values) { if ($rule.PolicyStoreSourceType -eq 'Local') { $rule } }
}
function Get-NetFirewallApplicationFilter($AssociatedNetFirewallRule, $PolicyStore, [switch]$All) {
    if ($AssociatedNetFirewallRule) { return $AssociatedNetFirewallRule }
    foreach ($rule in $state.Values) { [pscustomobject]@{Program=$rule.Program; Rule=$rule} }
}
function Get-NetFirewallAddressFilter($AssociatedNetFirewallRule) { return $AssociatedNetFirewallRule }
function Get-NetFirewallPortFilter($AssociatedNetFirewallRule) { return $AssociatedNetFirewallRule }
function New-NetFirewallRule($PolicyStore,$Name,$DisplayName,$Group,$Description,$Program,$Direction,$Enabled,
                             $Action,$Profile,$Protocol,$RemoteAddress) {
    if ($PolicyStore -ne 'PersistentStore' -or $state.ContainsKey($Name) -or $Program -ne $mediaPath) { throw 'Unexpected create' }
    $rule = @{} + $PSBoundParameters
    foreach ($field in 'LocalPort','RemotePort','LocalAddress') { $rule[$field]='Any' }
    $rule['PolicyStoreSourceType']='Local'
    $state[$Name] = [pscustomobject]$rule
    $edits.Add("created $Name")
}
function Remove-NetFirewallRule($PolicyStore,$Name) {
    if ($PolicyStore -ne 'PersistentStore' -or !$state.ContainsKey($Name) -or $Name -notlike 'DeskStream.Media.v1.*') { throw 'Unexpected removal' }
    $state.Remove($Name)
    $edits.Add("removed $Name")
}
function Assert-Policy($condition,$message) { if (!$condition) { throw $message } }
function Run-Policy($mode) {
    $policy = Join-Path $PSScriptRoot 'firewall.ps1'
    $tokens = $null; $errors = $null
    $ast = [Management.Automation.Language.Parser]::ParseFile($policy, [ref]$tokens, [ref]$errors)
    Assert-Policy (!$errors) 'Invalid policy syntax'
    foreach ($call in $ast.FindAll({ param($n) $n -is [Management.Automation.Language.CommandAst] }, $true)) {
        $command = $call.GetCommandName()
        if ($command -like '*NetFirewall*') {
            $mock = Get-Command $command
            Assert-Policy ($mock.CommandType -eq 'Function' -and $mock.ScriptBlock.File -eq $PSCommandPath) "Missing mock for $command"
        }
    }
    & $policy -Action $mode | Out-Null
}
function Add-Custom($name,$profiles,$protocol,$decision,$scope) {
    $state[$name] = [pscustomobject]@{Name=$name;Profile=$profiles;Protocol=$protocol;Action=$decision;Direction='Inbound';
        RemoteAddress=$scope;Program=$mediaPath;PolicyStoreSourceType='Local';Group='Existing';Description='Owner';Enabled='True'}
}
Run-Policy Restricted
Assert-Policy ($state.Count -eq 6 -and @($state.Values | Where-Object Action -ne 'Block').Count -eq 0) 'Expected six restricted decisions'
$edits.Clear()
Run-Policy Restricted
Assert-Policy ($edits.Count -eq 0) 'Repeated setup changed policy'
Run-Policy LocalUdp
Assert-Policy ($state.Count -eq 6) 'Unexpected LAN rules'
foreach ($name in 'Domain','Private') {
    $udp = $state["DeskStream.Media.v1.$name.UDP.LocalSubnet"]
    Assert-Policy ($udp.Action -eq 'Allow' -and $udp.RemoteAddress -eq 'LocalSubnet') 'Wrong UDP exception'
    Assert-Policy (!$state.ContainsKey("DeskStream.Media.v1.$name.UDP.Block")) 'Installer deny shadows LAN opt-in'
}
Assert-Policy ($state['DeskStream.Media.v1.Public.UDP.Block'].Action -eq 'Block') 'Public opened unexpectedly'
Run-Policy Remove
Assert-Policy ($state.Count -eq 0) 'Uninstall left owned rules'
Add-Custom 'Public.TCP' 'Public' 'TCP' 'Allow' 'Any'
Add-Custom 'Public.UDP' 'Public' 'UDP' 'Allow' 'Any'
Run-Policy Restricted
Assert-Policy ($state.Count -eq 6 -and $state['Public.UDP'].Action -eq 'Allow' -and $state['Public.TCP'].Action -eq 'Allow') 'Failed to preserve Public policy'
foreach ($name in 'Domain','Private') {
    Assert-Policy ($state["DeskStream.Media.v1.$name.TCP.Block"] -and $state["DeskStream.Media.v1.$name.UDP.Block"]) 'Missing uncovered profile'
}
Add-Custom 'Admin.Deny' 'Private' 'UDP' 'Block' '10.1.2.3'
Run-Policy LocalUdp
Assert-Policy (!$state.ContainsKey('DeskStream.Media.v1.Private.UDP.LocalSubnet') -and !$state.ContainsKey('DeskStream.Media.v1.Private.UDP.Block')) 'Shadowed an admin-managed slot'
Assert-Policy ($state['Admin.Deny'].RemoteAddress -eq '10.1.2.3') 'Changed admin address'
Run-Policy Remove
Assert-Policy ($state.Count -eq 3) 'Removed another owner decision'
Add-Custom 'DeskStream.Media.v1.Domain.TCP.Block' 'Public' 'TCP' 'Allow' 'Any'
$state['DeskStream.Media.v1.Domain.TCP.Block'].Program = 'C:\another.exe'
Run-Policy Restricted
Run-Policy Remove
Assert-Policy ($state.Count -eq 4 -and $state['DeskStream.Media.v1.Domain.TCP.Block'].Program -eq 'C:\another.exe') 'Removed a foreign name collision'
Write-Output 'Passed restricted install, repeat/upgrade, private/domain opt-in, public rules, admin override, name collision and uninstall (in-memory).'
