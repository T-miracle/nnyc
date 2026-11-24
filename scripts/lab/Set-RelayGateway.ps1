# Bind two host-only TCP forwards to the lab switch. Reapply after the WSL NAT address changes.
[CmdletBinding()]
param(
    [string] $Distro = 'Ubuntu',
    [string] $Switch = 'DeskStream-Lab',
    [System.Net.IPAddress] $Gateway = '192.168.247.1',
    [System.Net.IPAddress] $Guest = '192.168.247.2',
    [switch] $Remove
)
$ErrorActionPreference = 'Stop'
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run this gateway step from an elevated host shell.'
}
if ($Gateway.AddressFamily -ne 'InterNetwork' -or $Guest.AddressFamily -ne 'InterNetwork') {
    throw 'Supply IPv4 host and guest addresses on the lab switch.'
}
$gw = $Gateway.IPAddressToString
$ports = @(18443, 13478)
$ruleName = 'DeskStreamVmLabRelayIngress'
$ruleGroup = 'DeskStream VM Lab'
$owner = 'HKLM:\Software\DeskStream\VmLabRelay'
$proxy = 'HKLM:\SYSTEM\CurrentControlSet\Services\PortProxy\v4tov4\tcp'
$tag = Get-ItemProperty -LiteralPath $owner -ErrorAction SilentlyContinue
$rule = Get-NetFirewallRule -Name $ruleName -ErrorAction SilentlyContinue
if ($rule -and ($rule.Group -ne $ruleGroup -or -not $tag)) { throw "Conflicting firewall rule: $ruleName" }
if ($tag -and $tag.Gateway -ne $gw) { throw "Remove the existing gateway first: $($tag.Gateway)" }
function Read-Forward([int] $Port) {
    $key = Get-Item -LiteralPath $proxy -ErrorAction SilentlyContinue
    if ($key) { $key.GetValue("$gw/$Port") }
}
if (-not $Remove) {
    $adapter = "vEthernet ($Switch)"
    $lab = Get-NetIPAddress -InterfaceAlias $adapter -AddressFamily IPv4 |
        Where-Object IPAddress -eq $gw
    if (-not $lab) { throw "Expected $gw on the internal switch interface $adapter." }
    if ((Get-VMSwitch -Name $Switch).SwitchType -ne 'Internal') { throw 'Expected an internal Hyper-V switch.' }
    $labPrefix = $lab.PrefixLength
    $hostBytes = $Gateway.GetAddressBytes()
    $guestBytes = $Guest.GetAddressBytes()
    for ($i = 0; $i -lt $labPrefix; $i++) {
        $octet = [Math]::Floor($i / 8)
        $bit = 1 -shl (7 - ($i % 8))
        if (($hostBytes[$octet] -band $bit) -ne ($guestBytes[$octet] -band $bit)) {
            throw 'Guest address is outside the internal subnet.'
        }
    }
    if ($Guest.Equals($Gateway)) { throw 'The guest needs its own internal IPv4 address.' }
    Push-Location (Resolve-Path "$PSScriptRoot/../..")
    try {
        $reply = & wsl.exe -d $Distro --exec python3 scripts/lab/relay.py status
        if ($LASTEXITCODE) { throw 'Start the WSL lab before applying host forwards.' }
        $target = [System.Net.IPAddress]::Parse(($reply | ConvertFrom-Json).wsl).IPAddressToString
    } finally { Pop-Location }
    if ((Get-Service iphlpsvc).Status -ne 'Running') { throw 'Windows IP Helper must be running for portproxy.' }
}
foreach ($port in $ports) {
    $current = Read-Forward $port
    $oldTarget = if ($tag) { $tag."Forward$port" }
    if ($current -and ($current -ne $oldTarget)) {
        throw "Unowned TCP forward at $gw/$port. Existing setting preserved."
    }
}
if (-not $Remove) {
    if (-not $tag) { New-Item -Path $owner -Force | Out-Null }
    Set-ItemProperty -Path $owner -Name Gateway -Value $gw
    if ($rule) {
        $af = $rule | Get-NetFirewallAddressFilter
        $pf = $rule | Get-NetFirewallPortFilter
        $intf = $rule | Get-NetFirewallInterfaceFilter
        if ($rule.Direction -ne 'Inbound' -or $rule.Action -ne 'Allow' -or $rule.Enabled -ne 'True' -or
            ($af.LocalAddress -join ',') -ne $gw -or ($af.RemoteAddress -join ',') -ne $Guest.IPAddressToString -or
            ($intf.InterfaceAlias -join ',') -ne $adapter -or $pf.Protocol -ne 'TCP' -or
            (@($pf.LocalPort | Sort-Object) -join ',') -ne (@($ports | Sort-Object { "$_" }) -join ',')) {
            throw 'Existing lab firewall scope differs. Remove the old configuration before reapplying.'
        }
    } else {
        New-NetFirewallRule -Name $ruleName -DisplayName 'DeskStream lab guest to WSL relay' -Group $ruleGroup `
            -Direction Inbound -Action Allow -Protocol TCP -LocalPort $ports -LocalAddress $gw `
            -RemoteAddress $Guest.IPAddressToString -InterfaceAlias $adapter -Profile Any | Out-Null
    }
}
foreach ($port in $ports) {
    $current = Read-Forward $port
    if ($Remove) {
        if ($current) {
            & netsh.exe interface portproxy delete v4tov4 "listenaddress=$gw" "listenport=$port" | Out-Null
            if ($LASTEXITCODE) { throw "Could not remove $gw/$port." }
        }
    } elseif ($current -ne "$target/$port") {
        $verb = if ($current) { 'set' } else { 'add' }
        & netsh.exe interface portproxy $verb v4tov4 "listenaddress=$gw" "listenport=$port" `
            "connectaddress=$target" "connectport=$port" | Out-Null
        if ($LASTEXITCODE) { throw "Could not set $gw/$port." }
        Set-ItemProperty -Path $owner -Name "Forward$port" -Value "$target/$port"
        if ((Read-Forward $port) -ne "$target/$port") { throw "Forward verification failed for $gw/$port." }
    }
}
if ($Remove) {
    if ($rule) { Remove-NetFirewallRule -Name $ruleName }
    if ($tag) { Remove-Item -LiteralPath $owner }
} else {
    "Configured $gw TCP 18443,13478 -> $target; guest $Guest."
}
