# Called by the elevated installer before starting any installed desktop component.
param([Parameter(Mandatory)][ValidateSet('Restricted','LocalUdp','Remove')][string]$Action)
$ErrorActionPreference = 'Stop'
$programFiles64 = if ([Environment]::Is64BitProcess) { [Environment]::GetFolderPath('ProgramFiles') } else { $env:ProgramW6432 }
$program = Join-Path $programFiles64 'DeskStream\desk-media.exe'
$group = 'DeskStream installer media rules'
$owner = 'DeskStream.Windows.x64 media firewall policy v1'
$profiles = @('Public','Private','Domain')
$rules = [ordered]@{}
$wanted = @{}
foreach ($networkProfile in $profiles) {
    foreach ($protocol in 'TCP','UDP') {
        $slot = "$networkProfile.$protocol"
        $name = "DeskStream.Media.v1.$slot.Block"
        $rules[$name] = @{ Profile=$networkProfile; Protocol=$protocol; RemoteAddress='Any'; Action='Block' }
        $wanted[$slot] = $name
        if ($networkProfile -ne 'Public' -and $protocol -eq 'UDP') {
            $name = "DeskStream.Media.v1.$slot.LocalSubnet"
            $rules[$name] = @{ Profile=$networkProfile; Protocol=$protocol; RemoteAddress='LocalSubnet'; Action='Allow' }
            if ($Action -eq 'LocalUdp') { $wanted[$slot] = $name }
        }
    }
}
function ManagedRule($rule) {
    $spec = $rules[$rule.Name]
    if (!$spec -or $rule.Group -ne $group -or $rule.Description -ne $owner -or
            $rule.Direction -ne 'Inbound' -or $rule.Enabled -ne 'True' -or $rule.Action -ne $spec.Action -or
            $rule.Profile -ne $spec.Profile) { return $false }
    $application = Get-NetFirewallApplicationFilter -AssociatedNetFirewallRule $rule
    $port = Get-NetFirewallPortFilter -AssociatedNetFirewallRule $rule
    $address = Get-NetFirewallAddressFilter -AssociatedNetFirewallRule $rule
    $protocolNumber = if ($spec.Protocol -eq 'UDP') { '17' } else { '6' }
    return ([Environment]::ExpandEnvironmentVariables($application.Program) -eq $program -and
        [string]$port.Protocol -in $spec.Protocol,$protocolNumber -and ($port.LocalPort -join ',') -eq 'Any' -and
        ($port.RemotePort -join ',') -eq 'Any' -and ($address.LocalAddress -join ',') -eq 'Any' -and
        ($address.RemoteAddress -join ',') -eq $spec.RemoteAddress)
}
$owned = @{}
$preserved = @{}
foreach ($r in Get-NetFirewallRule -PolicyStore PersistentStore -All) {
    if ($rules.Contains($r.Name)) {
        if (ManagedRule $r) { $owned[$r.Name] = $r }
        else {
            $spec = $rules[$r.Name]
            $preserved["$($spec.Profile).$($spec.Protocol)"] = $true
        }
    }
}
if ($Action -eq 'Remove') {
    foreach ($name in $owned.Keys) { Remove-NetFirewallRule -PolicyStore PersistentStore -Name $name }
    return
}

# Protect each covered profile/protocol, including user prompt choices and GPOs. A port- or
# address-restricted rule keeps its whole slot so an installer block cannot shadow its scope.
foreach ($application in Get-NetFirewallApplicationFilter -PolicyStore ActiveStore -All) {
    if (!$application.Program -or [Environment]::ExpandEnvironmentVariables($application.Program) -ne $program) { continue }
    foreach ($r in Get-NetFirewallRule -AssociatedNetFirewallApplicationFilter $application -PolicyStore ActiveStore) {
        if ($r.Direction -ne 'Inbound' -or ($owned.ContainsKey($r.Name) -and $r.PolicyStoreSourceType -ne 'GroupPolicy')) { continue }
        $existingProfiles = [string]$r.Profile -split ',\s*'
        $existingProtocol = [string](Get-NetFirewallPortFilter -AssociatedNetFirewallRule $r).Protocol
        foreach ($networkProfile in $profiles) {
            if ('Any' -notin $existingProfiles -and $networkProfile -notin $existingProfiles) { continue }
            if ($existingProtocol -in 'Any','256','TCP','6') { $preserved["$networkProfile.TCP"] = $true }
            if ($existingProtocol -in 'Any','256','UDP','17') { $preserved["$networkProfile.UDP"] = $true }
        }
    }
}
foreach ($slot in $preserved.Keys) { $wanted.Remove($slot) }
# Install the desired policy before retiring old rules. On a failed transition the old deny
# stays in force and the next install can resume with the same stable names.
foreach ($name in $wanted.Values) {
    if (!$owned.ContainsKey($name)) {
        $spec = $rules[$name].Clone()
        New-NetFirewallRule -PolicyStore PersistentStore -Name $name -DisplayName $name -Group $group -Description $owner `
            -Program $program -Direction Inbound -Enabled True @spec | Out-Null
    }
}
foreach ($name in $owned.Keys) {
    if ($name -notin $wanted.Values) { Remove-NetFirewallRule -PolicyStore PersistentStore -Name $name }
}
if ($preserved.Count) {
    Write-Output ('Preserved application policy for ' + (($preserved.Keys | Sort-Object) -join ', '))
    exit 10
}
