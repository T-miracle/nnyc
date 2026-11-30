# Read-only Hyper-V PowerShell Direct probe. Run in an elevated 64-bit Windows PowerShell.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][guid]$VMId,
    [Parameter(Mandatory)][string]$DiskReceipt,
    [Parameter(Mandatory)][string]$OutputPath,
    [pscredential]$GuestCredential
)
$ErrorActionPreference = 'Stop'
$identity = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if (![Environment]::Is64BitProcess -or !$identity.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Use elevated 64-bit Windows PowerShell on the host.'
}
$vm = Get-VM -Id $VMId
if ($VMId -eq [guid]::Empty -or $vm.Id -ne $VMId -or $vm.Name -cne 'DeskStream-Win11-Test' -or
    $vm.Notes -cne 'DeskStream local Windows guest test lab (v1)' -or $vm.Generation -ne 2 -or $vm.State -ne 'Running') {
    throw 'Expected the identified running DeskStream generation 2 guest.'
}
$record = Get-Content -LiteralPath $DiskReceipt -Encoding UTF8 -Raw | ConvertFrom-Json
if ($record.format -ne 1 -or $record.state -ne 'attached' -or $record.vm_id -ne $VMId.ToString() -or
    $record.label -cne 'DSTREAMTEST' -or $record.size_bytes -ne 1536MB -or
    [guid]$record.disk_guid -eq [guid]::Empty -or [guid]$record.partition_guid -eq [guid]::Empty) {
    throw 'Expected its attached DSTREAMTEST receipt.'
}
$drive = @(Get-VMHardDiskDrive -VM $vm | Where-Object { $_.Path -eq $record.vhd_path -and $_.Id.ToString() -eq $record.attachment_id })
if ($drive.Count -ne 1 -or $drive[0].ControllerType -ne 'SCSI') { throw 'Exchange disk attachment changed.' }
$path = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputPath)
if ((Test-Path -LiteralPath $path) -or !(Test-Path -LiteralPath ([IO.Path]::GetDirectoryName($path)) -PathType Container)) {
    throw 'Use a new result filename in an existing directory.'
}
if (!$GuestCredential) {
    $GuestCredential = Get-Credential -Message 'Windows guest administrator for read-only DeskStream diagnostics'
}
if (!$GuestCredential) { throw 'No guest credentials supplied.' }
try { $session = New-PSSession -VMId $VMId -Credential $GuestCredential }
catch { throw 'PowerShell Direct could not open a guest session. Verify the guest Windows credentials and VM integration service.' }
try {
    $payload = Invoke-Command -Session $session -ArgumentList $record.disk_guid,$record.partition_guid -ScriptBlock {
        param([guid]$DiskGuid, [guid]$PartitionGuid)
        $ErrorActionPreference = 'Stop'
        function Select-DeskEvidence($document,[string]$kind) {
            function Choice($value,$list) {
                if ($value -is [string] -and $value -cin $list) { return $value }
                return $null
            }
            function CountValue($value) {
                if (($value -is [int] -or $value -is [long]) -and $value -ge 0 -and $value -le [int]::MaxValue) { return $value }
                return $null
            }
            function Flag($value) {
                if ($value -is [bool]) { return $value }
                return $null
            }
            function RetestError($message) {
                if ([string]::IsNullOrEmpty($message)) { return $null }
                switch -Regex ($message) {
                    '^(The installed console returned invalid JSON|Invalid object passed in|\u4f20\u5165\u7684\u5bf9\u8c61\u65e0\u6548)' { return 'console-json' }
                    'cancelled|canceled|\u53d6\u6d88|0x800704c7' { return 'cancelled' }
                    'installer or its checksum|Protected installer copy differs' { return 'package-integrity' }
                    'Expected the installed automatic DeskStreamHost' { return 'service-identity' }
                    'verify service restoration' { return 'service-restoration' }
                    'media worker is active|old DeskStream client did not close' { return 'client-in-use' }
                    'Installer (exit|phase)|installed application did not pass' { return 'upgrade-exit' }
                    'Expected the enrolled, idle guest' { return 'idle-profile' }
                    'Console did not return|software/relay settings|temporary console' { return 'console-settings' }
                    'Measurement GUI exited|did not create the report|waiting for ordinary-user measurement' { return 'gui-start' }
                    default { return 'other' }
                }
            }
            if ($kind -eq 'retest') {
                $v = $document.admin.verified_version
                $version = if ($v -is [string] -and $v -cmatch '^\d{1,3}\.\d{1,3}\.\d{1,3}$') { $v } else { $null }
                return [ordered]@{status=(Choice $document.status @('complete','failed')); options_verified=(Flag $document.options_verified)
                    verified_version=$version; service_restored=(Flag $document.admin.service_restored)
                    error_category=(RetestError $document.error); admin_error_category=(RetestError $document.admin.error)}
            }
            $media = @()
            $encoders = @('h264_nvenc','h264_qsv','h264_amf','libopenh264','nvd3d11h264enc','qsvh264enc','amfh264enc','mfh264enc','x264enc')
            $categories = @('no-capture-encoder','capture-no-buffer','monitor-unavailable','missing-component','caps-negotiation',
                'access-denied','audio-device','graphics-device','unclassified')
            if ($document.format -ne 1 -or $document.kind -cne 'guest-local-media-diagnostic') { throw 'Unknown media report.' }
            foreach ($test in @($document.media | Select-Object -First 2)) {
                if ($test.forced_software -isnot [bool]) { continue }
                $ice = [ordered]@{}
                foreach ($k in 'host','srflx','prflx','relay','other') { $ice[$k] = CountValue $test.ice.$k }
                $errors = [ordered]@{}
                foreach ($k in $categories) {
                    $count = CountValue $test.errors.$k
                    if ($null -ne $count) { $errors[$k]=$count }
                }
                $failures = [ordered]@{}
                foreach ($k in $encoders) {
                    $category = Choice $test.encoder_probe_failures.$k $categories
                    if ($category) { $failures[$k]=$category }
                }
                $media += [ordered]@{forced_software=$test.forced_software; ready=(Flag $test.ready)
                    ready_ms=(CountValue $test.ready_ms); offer_ms=(CountValue $test.offer_ms); offers=(CountValue $test.offers)
                    elapsed_ms=(CountValue $test.elapsed_ms); stderr_lines=(CountValue $test.stderr_lines); invalid_lines=(CountValue $test.invalid_lines)
                    stop_reason=(Choice $test.stop_reason @('worker-exited','ready-and-offer','deadline','worker-io-error'))
                    encoder=(Choice $test.encoder $encoders); source=(Choice $test.capture_source @('dxgi','gdi','gdiscreencapsrc','d3d11screencapturesrc'))
                    ice=$ice; errors=$errors; encoder_probe_failures=$failures}
            }
            return [ordered]@{media=$media; active_render_endpoints=(CountValue $document.active_render_endpoints)
                graphics_adapters=(CountValue $document.graphics_adapter_count)}
        }
        function Read-Report($file,[string]$kind) {
            if (!$file) { return @{state='missing'} }
            try {
                if ($file -isnot [IO.FileInfo] -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
                    $file.Length -le 0 -or $file.Length -gt 8MB) { return @{state='invalid-file'} }
                $doc = [IO.File]::ReadAllText($file.FullName) | ConvertFrom-Json
                return @{state='read'; summary=(Select-DeskEvidence $doc $kind)}
            } catch { return @{state='invalid-or-unreadable'} }
        }
        $base = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'DeskStream'
        $exe = Join-Path $base 'desk-client.exe'
        $ver = (Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\DeskStream.Windows.x64_is1' -ErrorAction SilentlyContinue).DisplayVersion
        $service = Get-CimInstance Win32_Service -Filter "Name='DeskStreamHost'" -ErrorAction SilentlyContinue
        $state = if (!$service) { 'missing' } elseif ($service.PathName -ine ('"'+(Join-Path $base 'desk-service.exe')+'"')) { 'unexpected-path' }
            elseif ($service.State -in @('Running','Stopped','Start Pending','Stop Pending','Paused','Continue Pending','Pause Pending')) { $service.State } else { 'unknown' }
        $out = [ordered]@{installed_client_present=(Test-Path -LiteralPath $exe -PathType Leaf); binary_version=$null; registered_version=$null
            service=$state; exchange='disk-not-found'; retest=$null; diagnostic=$null}
        # Compare the installed binary with release artifacts without starting a client.
        if ($out.installed_client_present -and !((Get-Item -LiteralPath $base).Attributes -band [IO.FileAttributes]::ReparsePoint) -and
            !((Get-Item -LiteralPath $exe).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            $out.binary_version = switch ((Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash) {
                '3518C5E2A0641D1D3621A747E6D29691376F5248E7862E57BE328340E3BC193E' { '0.1.1' }
                'C0A53B798D9779F02A9F35E6592B9324A89BD80429A112083C2632E9FAF3C24F' { '0.1.2' }
                default { 'unrecognized-build' }
            }
        }
        if ($ver -is [string] -and $ver -cmatch '^\d{1,3}\.\d{1,3}\.\d{1,3}$') { $out.registered_version=$ver }
        try {
            $disk = @(Get-Disk | Where-Object { $_.Guid -and [guid]$_.Guid -eq $DiskGuid -and $_.Size -eq 1536MB -and !$_.IsSystem -and !$_.IsBoot })
            if ($disk.Count -eq 1) {
                $out.exchange='partition-not-found'
                $part = @($disk[0] | Get-Partition | Where-Object { $_.Guid -and [guid]$_.Guid -eq $PartitionGuid })
                if ($part.Count -eq 1) {
                    $out.exchange='volume-unavailable'
                    $vol = $part[0] | Get-Volume
                    if ($vol.FileSystemLabel -ceq 'DSTREAMTEST' -and $vol.DriveLetter) {
                        $out.exchange='results-directory-missing'
                        $folder = Get-Item -LiteralPath ($vol.DriveLetter + ':\results') -ErrorAction SilentlyContinue
                        if ($folder -is [IO.DirectoryInfo] -and !($folder.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                            $out.exchange='mounted'
                            $out.exchange_letter=[string]$vol.DriveLetter
                            $out.launcher_present=Test-Path -LiteralPath (Join-Path $folder.Parent.FullName 'Start-GuestRetest.cmd') -PathType Leaf
                            $out.probe_present=Test-Path -LiteralPath (Join-Path $folder.Parent.FullName 'Collect-GuestDiagnostics.ps1') -PathType Leaf
                            $out.retest=Read-Report (Get-Item -LiteralPath (Join-Path $folder.FullName 'guest-test.json') -ErrorAction SilentlyContinue) 'retest'
                            $last = $folder.EnumerateFiles('guest-diagnostic-*.json') | Where-Object {
                                $_.Name -cmatch '^guest-diagnostic-\d{8}-\d{6}-[0-9a-f]{32}\.json$'
                            } | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
                            $out.diagnostic=Read-Report $last 'diagnostic'
                        }
                    }
                }
            }
        } catch { $out.exchange='inspection-failed' }
        $out | ConvertTo-Json -Depth 9 -Compress
    }
    $result = [ordered]@{format=1; source='PowerShell Direct'; vm_id=$VMId.ToString(); observed_utc=[DateTime]::UtcNow.ToString('o')
        guest=($payload | ConvertFrom-Json)}
    $json=$result | ConvertTo-Json -Depth 12
    $temp=$path+'.'+[guid]::NewGuid().ToString('N')+'.tmp'
    try {
        [IO.File]::WriteAllText($temp,$json,[Text.UTF8Encoding]::new($false))
        [IO.File]::Move($temp,$path)
    } finally { if ([IO.File]::Exists($temp)) { [IO.File]::Delete($temp) } }
    Get-Item -LiteralPath $path | Select-Object FullName,Length
} finally { Remove-PSSession $session }
