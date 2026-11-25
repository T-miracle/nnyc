# Configure a Windows lab endpoint. Copy only the public ca.crt into the guest.
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string] $CertificatePath,
    [Parameter(Mandatory)] [ValidatePattern('^[0-9a-fA-F]{64}$')] [string] $CertificateSha256,
    [System.Net.IPAddress] $Gateway = '192.168.247.1',
    [ValidateSet('CurrentUser', 'LocalMachine')] [string] $Store = 'CurrentUser',
    [switch] $Remove
)
$ErrorActionPreference = 'Stop'
$name = 'deskstream.test'
$marker = '# DeskStream-VM-Lab'
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run elevated on the selected lab endpoint to edit its hosts file.'
}
if ($Gateway.AddressFamily -ne 'InterNetwork') { throw 'Supply an IPv4 lab gateway.' }
$resolved = Resolve-Path -LiteralPath $CertificatePath
if ($resolved.Provider.Name -ne 'FileSystem') { throw 'Supply a public CA certificate file.' }
# PowerShell 5.1 prefixes UNC .Path with its provider name. .NET requires the native path.
$bytes = [IO.File]::ReadAllBytes($resolved.ProviderPath)
if ([Security.Cryptography.X509Certificates.X509Certificate2]::GetCertContentType($bytes) -ne 'Cert') {
    throw 'Expected one public CA certificate.'
}
$cert = [Security.Cryptography.X509Certificates.X509Certificate2]::new($bytes)
$hash = [Security.Cryptography.SHA256]::Create()
try { $digest = [BitConverter]::ToString($hash.ComputeHash($cert.RawData)).Replace('-', '') } finally { $hash.Dispose() }
if ($digest -ne $CertificateSha256 -or $cert.HasPrivateKey -or $cert.Subject -notlike 'CN=DeskStream VM Lab *') {
    throw 'Public lab CA identity does not match the supplied DER SHA-256.'
}
$certPath = "Cert:\$Store\Root\$($cert.Thumbprint)"
$hostsPath = Join-Path $env:SystemRoot 'System32\drivers\etc\hosts'
$encoding = [Text.Encoding]::GetEncoding(28591)
$line = "$($Gateway.IPAddressToString) $name $marker"
$storePrefix = if ($Store -eq 'LocalMachine') { 'HKLM:' } else { 'HKCU:' }
$ownership = "$storePrefix\Software\DeskStream\VmLabTrust\$($cert.Thumbprint)"
$file = [IO.File]::Open($hostsPath, 'Open', 'ReadWrite', 'Read')
try {
    $bytes = New-Object byte[] ([int]$file.Length)
    $read = 0
    while ($read -lt $bytes.Length) {
        $count = $file.Read($bytes, $read, $bytes.Length - $read)
        if ($count -eq 0) { throw 'Unexpected end of hosts file.' }
        $read += $count
    }
    $original = $encoding.GetString($bytes)
    $exact = '(?m)^' + [regex]::Escape($line) + '(?:\r?\n|\z)'
    $rest = [regex]::Replace($original, $exact, '')
    foreach ($entry in $rest.Split([char]10)) {
        if (($entry.Split('#')[0] -split '\s+') -contains $name -or $entry.Contains($marker)) {
            throw "Conflicting hosts entry for $name. Inspect the existing entry."
        }
    }
    $newHosts = $original
    if ($Remove) {
        $newHosts = $rest
        if (Test-Path -LiteralPath $ownership) {
            if (Test-Path -LiteralPath $certPath) { Remove-Item -LiteralPath $certPath }
            Remove-Item -LiteralPath $ownership
        }
    } else {
        if (-not (Test-Path -LiteralPath $certPath)) {
            # Import the exact certificate whose DER fingerprint was checked, without reopening the file.
            $trust = [Security.Cryptography.X509Certificates.X509Store]::new('Root', [Security.Cryptography.X509Certificates.StoreLocation]$Store)
            try {
                $trust.Open([Security.Cryptography.X509Certificates.OpenFlags]::ReadWrite)
                $trust.Add($cert)
            } finally { $trust.Close() }
            if (-not (Test-Path -LiteralPath $ownership)) { New-Item -Path $ownership -Force | Out-Null }
        }
        if ($original -notmatch $exact) {
            $separator = if ($original -and -not $original.EndsWith("`n")) { "`r`n" } else { '' }
            $newHosts = $original + $separator + $line + "`r`n"
        }
    }
    if ($newHosts -cne $original) {
        $bytes = $encoding.GetBytes($newHosts)
        $file.Position = 0
        $file.Write($bytes, 0, $bytes.Length)
        $file.SetLength($bytes.Length)
        $file.Flush()
    }
} finally { $file.Dispose() }
if (-not $Remove) {
    # Actual Schannel verification with the system certificate store and endpoint DNS mapping.
    & curl.exe --noproxy '*' --ssl-revoke-best-effort --silent --show-error --fail --max-time 8 "https://${name}:18443/healthz"
    if ($LASTEXITCODE) { throw 'TLS health check failed. Verify the private switch and host gateway forwarding.' }
}
