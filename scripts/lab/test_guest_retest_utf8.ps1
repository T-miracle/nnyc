# Exercise the real subprocess readers without a guest, enrolled device or display.
$ErrorActionPreference='Stop'
foreach($name in 'Start-GuestRetest','Collect-GuestDiagnostics') {
    $src=Join-Path $PSScriptRoot ($name+'.ps1')
    $ast=[Management.Automation.Language.Parser]::ParseFile($src,[ref]$null,[ref]$null)
    foreach($fn in $ast.FindAll({param($v) $v -is [Management.Automation.Language.FunctionDefinitionAst]},$true)){
        if($fn.Name -cin @('Set-RetestOptions','Test-MediaStartup','Read-MediaLine','Get-ErrorCategory')){
            . ([scriptblock]::Create($fn.Extent.Text))
        }
    }
}
$dir=[IO.Directory]::CreateDirectory((Join-Path ([IO.Path]::GetTempPath()) ('desk-utf8-'+[guid]::NewGuid().ToString('N'))))
$client=Join-Path $dir.FullName 'desk-media.exe'
$cs=Join-Path $dir.FullName 'fixture.cs'
$code=@'
using System;
using System.IO;
using System.Text;
class Fixture {
    static int Main(string[] args) {
        var utf8 = new UTF8Encoding(false, true);
        var input = new StreamReader(Console.OpenStandardInput(), utf8, false);
        var output = new StreamWriter(Console.OpenStandardOutput(), utf8) { AutoFlush = true };
        var view = "{\"type\":\"view\",\"view\":{\"signed\":true,\"allow\":true,\"status\":\"\u4fe1\u4ee4\u5df2\u8fde\u63a5\",\"session\":\"\",\"relay\":true,\"force_software\":true}}";
        if (args[0] == "sample") { output.WriteLine(view); return 0; }
        if (args[0] == "host") {
            string init = input.ReadLine();
            if (init == null || !init.Contains("\u6d4b\u8bd5")) return 2;
            output.WriteLine("{\"type\":\"ready\",\"encoder\":\"x264enc\",\"capture_source\":\"gdiscreencapsrc\"}");
            output.WriteLine("{\"type\":\"sdp\",\"kind\":\"offer\",\"sdp\":\"v=0\\r\\n\"}");
            input.ReadLine();
            return 0;
        }
        string msg;
        while ((msg = input.ReadLine()) != null && !msg.Contains("\"quit\"")) {
            if (msg.Contains("\"inspect\"")) {
                output.WriteLine(Environment.GetEnvironmentVariable("DESKSTREAM_UTF8_FIXTURE_BAD") == "1" ? "{\"PRIVATE-FIXTURE\" }" : view);
            }
        }
        return 0;
    }
}
'@
$previous=[Environment]::GetEnvironmentVariable('DESKSTREAM_UTF8_FIXTURE_BAD')
try {
    [IO.File]::WriteAllText($cs,$code,[Text.Encoding]::ASCII)
    $csc=Join-Path $env:SystemRoot 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
    & $csc /nologo /target:exe "/out:$client" $cs
    if($LASTEXITCODE -ne 0){throw 'Could not build the isolated fixture.'}
    $legacy=[Diagnostics.ProcessStartInfo]::new($client,'sample')
    $legacy.UseShellExecute=$false
    $legacy.CreateNoWindow=$true
    $legacy.RedirectStandardOutput=$true
    $legacy.StandardOutputEncoding=[Text.Encoding]::GetEncoding(936)
    $proc=[Diagnostics.Process]::Start($legacy)
    try {
        $wrong=$proc.StandardOutput.ReadLine()
        $proc.WaitForExit()
    } finally {$proc.Dispose()}
    try {$bad=ConvertFrom-Json -InputObject $wrong -ErrorAction Stop} catch {$bad=$null}
    $expected=-join [char[]]@(0x4fe1,0x4ee4,0x5df2,0x8fde,0x63a5)
    if($bad.view.status -ceq $expected){throw 'Legacy CP936 fixture unexpectedly preserved the UTF-8 view.'}
    if($PSVersionTable.PSVersion.Major -eq 5 -and $null -ne $bad){throw 'Expected a Windows PowerShell 5.1 JSON parse failure.'}
    $env:DESKSTREAM_UTF8_FIXTURE_BAD='0'
    Set-RetestOptions
    $device=-join [char[]]@(0x6d4b,0x8bd5)
    $probe=Test-MediaStartup $dir.FullName $true $device
    if (!$probe.ready -or $probe.offers -ne 1 -or $probe.exit_code -ne 0){throw 'Round-trip UTF-8 media initialization failed.'}
    $env:DESKSTREAM_UTF8_FIXTURE_BAD='1'
    try {Set-RetestOptions; throw 'Expected a malformed view to fail.'}
    catch {if($_.Exception.Message -cne 'The installed console returned invalid JSON.'){throw 'Unexpected or unsanitized diagnostic message.'}}
} finally {
    [Environment]::SetEnvironmentVariable('DESKSTREAM_UTF8_FIXTURE_BAD',$previous)
    foreach($f in $client,$cs){if([IO.File]::Exists($f)){[IO.File]::Delete($f)}}
    [IO.Directory]::Delete($dir.FullName)
}
'Guest UTF-8 console and media pipe tests passed.'
