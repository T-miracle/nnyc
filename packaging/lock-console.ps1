# Uninstall helper for the component enrolled by DeskStream 0.1.18–0.1.28.
# New hosts use native Windows session notifications and never run this helper during setup.
[CmdletBinding()]
param([Parameter(Mandatory)][ValidateSet('Remove')][string]$Action)
$ErrorActionPreference = 'Stop'
$product = '{68004C83-DA18-42FB-A860-F168E67A72AE}'
$receiptPath = 'SOFTWARE\DeskStream\LockConsole'
$receipt = "HKLM:\$receiptPath"
$providerKey = 'HKLM:\SOFTWARE\TightVNC\Server'
$registration = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$product"

function Test-OwnedConfiguration($enrollment, $package, $config) {
    return $enrollment.Product -eq $product -and
        $enrollment.Owner -match '^S-1-(5-21|12-1)-[0-9-]+$' -and
        $enrollment.Pairing -is [byte[]] -and $enrollment.Pairing.Length -gt 0 -and
        $package.DisplayVersion -eq '2.8.91' -and
        $config.RfbPort -eq 5998 -and $config.LoopbackOnly -eq 1 -and
        $config.UseVncAuthentication -eq 1 -and $config.AcceptHttpConnections -eq 0
}

function Remove-Provider {
    if (!(Test-Path -LiteralPath $receipt)) { return }
    $enrollment = Get-ItemProperty -LiteralPath $receipt
    if ($enrollment.Product -ne $product) { throw 'Unrecognized legacy console receipt.' }
    if (Test-Path -LiteralPath $registration) {
        $package = Get-ItemProperty -LiteralPath $registration
        $config = Get-ItemProperty -LiteralPath $providerKey -ErrorAction SilentlyContinue
        if (!(Test-OwnedConfiguration $enrollment $package $config)) {
            Write-Warning 'Retained a separately managed or changed console installation.'
            return
        }
        $msiexec = Join-Path ([Environment]::SystemDirectory) 'msiexec.exe'
        $status = (Start-Process $msiexec -ArgumentList @('/x',$product,'/quiet','/norestart') -WindowStyle Hidden -Wait -PassThru).ExitCode
        if ($status -notin 0,1605,3010) { throw "Could not remove owned provider ($status)." }
        # The pinned MSI can retain server preferences when it removes its service.
        if (!(Get-Service tvnserver -ErrorAction SilentlyContinue) -and
            (Test-Path -LiteralPath $providerKey) -and (Get-ItemProperty -LiteralPath $providerKey).RfbPort -eq 5998) {
            [Microsoft.Win32.Registry]::LocalMachine.DeleteSubKey('SOFTWARE\TightVNC\Server\ServiceOnly',$false)
            if ((Get-Item -LiteralPath $providerKey).SubKeyCount -eq 0) {
                [Microsoft.Win32.Registry]::LocalMachine.DeleteSubKey('SOFTWARE\TightVNC\Server',$false)
            }
        }
    }
    [Microsoft.Win32.Registry]::LocalMachine.DeleteSubKey($receiptPath,$false)
}

try {
    $programs = [Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFiles)
    $expected = Join-Path $programs 'DeskStream\lock-console.ps1'
    if (![Environment]::Is64BitProcess -or [IO.Path]::GetFullPath($PSCommandPath) -ne $expected) {
        throw 'Run the installed 64-bit DeskStream legacy removal helper.'
    }
    $principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
    if (!$principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Removing the enrolled legacy component requires an administrator.'
    }
    Remove-Provider
    exit 0
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 20
}
