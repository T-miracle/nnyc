[Setup]
; Retain the installed identity and protected directory when upgrading from DeskStream.
AppId=DeskStream.Windows.x64
AppName=NN远程
AppVersion={#AppVersion}
AppPublisher=NN远程
DefaultDirName={autopf64}\DeskStream
DisableDirPage=yes
UsePreviousAppDir=no
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
PrivilegesRequired=admin
OutputBaseFilename={#OutputName}
OutputDir={#OutputPath}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
SetupIconFile=../crates/client/assets/app-icon.ico
VersionInfoDescription=NN远程 安装程序
VersionInfoProductName=NN远程
UninstallDisplayIcon={app}\desk-client.exe
CloseApplications=yes
RestartApplications=no
SetupLogging=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "chinese"; MessagesFile: "{#ChineseTranslation}"

[CustomMessages]
english.FullType=Full installation (control other PCs and host this PC)
chinese.FullType=完整安装（主控及被控）
english.ViewerType=Controller only
chinese.ViewerType=仅主控
english.Core=NN远程 desktop client
chinese.Core=NN远程 桌面客户端
english.HostComponents=Privacy display driver
chinese.HostComponents=防窥显示驱动
english.HostRole=Allow this PC to be configured as a host
chinese.HostRole=支持将本机配置为被控端
english.CustomType=Custom installation
chinese.CustomType=自定义安装
english.ComponentIssue=Some host features need attention. Their setup results are listed below. Run the full installer on the signed-in host to repair them.
chinese.ComponentIssue=以下被控功能需要检查。可在被控电脑登录 Windows 后重新运行完整安装包进行修复。
english.LocalUdpTask=Allow direct UDP from the local subnet on Private and Domain networks
chinese.LocalUdpTask=允许专用和域网络内的同子网设备通过 UDP 直连
english.LocalUdpGroup=Media firewall (existing administrator and user rules take precedence)
chinese.LocalUdpGroup=媒体防火墙（优先沿用此程序已有的管理员和用户规则）
english.CheckPrivacy=Check privacy display driver
chinese.CheckPrivacy=检测防窥驱动
english.PrivacyPresent=Windows detected an active, independent virtual display with a verified driver catalog.
chinese.PrivacyPresent=Windows 检测到独立启用的虚拟显示器，并已验证驱动程序目录签名。
english.PrivacyAbsent=No eligible private output is active. Run the full NN远程 installer on the host to repair the driver.
chinese.PrivacyAbsent=当前没有独立的防窥显示输出。可在被控电脑上重新运行 NN远程 完整安装包修复驱动。
english.PrivacyError=Windows could not check the display configuration. You can retry from NN远程.
chinese.PrivacyError=Windows 无法检查显示配置，可在 NN远程 中重试。

[Types]
Name: "full"; Description: "{cm:FullType}"
Name: "viewer"; Description: "{cm:ViewerType}"
Name: "custom"; Description: "{cm:CustomType}"; Flags: iscustom

[Components]
Name: "core"; Description: "{cm:Core}"; Types: full viewer; Flags: fixed
Name: "hosting"; Description: "{cm:HostRole}"; Types: full; Flags: checkablealone
Name: "hosting\tools"; Description: "{cm:HostComponents}"; Types: full

[Tasks]
Name: "localudp"; Description: "{cm:LocalUdpTask}"; GroupDescription: "{cm:LocalUdpGroup}"; Flags: unchecked

[Files]
Source: "service.ps1"; DestName: "service-setup.ps1"; Flags: dontcopy
Source: "{#RedistPath}"; DestName: "vc_redist.x64.exe"; Flags: dontcopy
Source: "{#BinaryPath}\desk-client.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinaryPath}\desk-media.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinaryPath}\desk-service.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "service.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "firewall.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "lock-console.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "privacy-display.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PrivacyMedia}"; DestDir: "{app}\components\display"; Components: hosting\tools; Flags: ignoreversion
Source: "THIRD-PARTY.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "THIRD-PARTY-WEBRTC.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "THIRD-PARTY-RUST.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "THIRD-PARTY-RUST.zip"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SdkPath}\bin\avcodec-62.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SdkPath}\bin\avutil-60.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SdkPath}\bin\swscale-9.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SdkPath}\bin\libopenh264.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SdkPath}\bin\libvpl.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SdkPath}\bin\libc++.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SdkPath}\bin\libunwind.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SdkPath}\licenses\*"; DestDir: "{app}\licenses\codecs"; Flags: ignoreversion
Source: "codecs\build.sh"; DestDir: "{app}\licenses\codecs"; Flags: ignoreversion
Source: "codecs\fetch.py"; DestDir: "{app}\licenses\codecs"; Flags: ignoreversion

[Icons]
Name: "{commonprograms}\NN远程"; Filename: "{app}\desk-client.exe"; WorkingDir: "{app}"; Components: hosting
Name: "{commonprograms}\NN远程"; Filename: "{app}\desk-client.exe"; WorkingDir: "{app}"; Parameters: "--viewer-only"; Check: not WizardIsComponentSelected('hosting')

[InstallDelete]
Type: files; Name: "{commonprograms}\DeskStream.lnk"
Type: filesandordirs; Name: "{app}\gstreamer"

[UninstallDelete]
Type: files; Name: "{app}\startup-status.json"
Type: files; Name: "{app}\host-enrollment.json"
Type: filesandordirs; Name: "{app}\HostRuntime"

[Code]
var
  PriorServiceRunning: Boolean;
  FinishedInstall: Boolean;
  PrivacyButton: TNewButton;
  ComponentIssues: String;
  SetupFailed, RebootDisplay: Boolean;

procedure CheckPrivacyDisplay(Sender: TObject);
var
  Status: Integer;
  MessageKey: String;
begin
  MessageKey := 'PrivacyError';
  PrivacyButton.Enabled := False;
  try
    if Exec(ExpandConstant('{app}\desk-service.exe'), '--has-privacy-display', '',
      SW_HIDE, ewWaitUntilTerminated, Status) then begin
      if Status = 0 then MessageKey := 'PrivacyPresent'
      else if Status = 2 then MessageKey := 'PrivacyAbsent';
    end;
    MsgBox(CustomMessage(MessageKey), mbInformation, MB_OK);
  finally
    PrivacyButton.Enabled := True;
  end;
end;

procedure InitializeWizard;
begin
  PrivacyButton := TNewButton.Create(WizardForm);
  PrivacyButton.Parent := WizardForm.FinishedPage;
  PrivacyButton.Caption := CustomMessage('CheckPrivacy');
  PrivacyButton.OnClick := @CheckPrivacyDisplay;
  PrivacyButton.Visible := False;
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if (CurPageID = wpFinished) and FinishedInstall and not WizardSilent then begin
    if ComponentIssues <> '' then
      WizardForm.FinishedLabel.Caption := CustomMessage('ComponentIssue') + #13#10 + ComponentIssues;
    PrivacyButton.SetBounds(WizardForm.FinishedLabel.Left,
      WizardForm.FinishedPage.ClientHeight - WizardForm.NextButton.Height - ScaleY(12),
      WizardForm.CalculateButtonWidth([PrivacyButton.Caption]), WizardForm.NextButton.Height);
    PrivacyButton.Visible := True;
  end;
end;

function ServiceAction(Script, Action: String; var Status: Integer): Boolean;
begin
  Result := Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
    '-NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "' + Script + '" -Action ' + Action,
    '', SW_HIDE, ewWaitUntilTerminated, Status);
end;

function GetCustomSetupExitCode: Integer;
begin
  if SetupFailed then Result := 24 else if ComponentIssues <> '' then Result := 23 else Result := 0;
end;

function UninstallNeedRestart: Boolean;
begin
  Result := RebootDisplay;
end;

function NeedRestart: Boolean;
begin
  Result := RebootDisplay;
end;

procedure ProvisionComponent(Script, Name: String);
var Status: Integer;
begin
  if not Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
      '-NoLogo -NoProfile -NonInteractive -ExecutionPolicy RemoteSigned -File "' +
      ExpandConstant('{app}\') + Script + '" -Action InstallHost', '', SW_HIDE, ewWaitUntilTerminated, Status) then
    Status := 99;
  RegWriteDWordValue(HKLM64, 'SOFTWARE\DeskStream\HostComponents', Name, Status);
  Log(Name + ' installation result: ' + IntToStr(Status));
  if Status <> 0 then ComponentIssues := ComponentIssues + Name + ' (' + IntToStr(Status) + ')' + #13#10;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Status: Integer;
  InstalledVersion: String;
  RequiredNumber, InstalledNumber: Int64;
  NeedRedist: Boolean;
begin
  Result := '';
  if CompareText(ExpandFileName(ExpandConstant('{app}')), ExpandConstant('{autopf64}\DeskStream')) <> 0 then begin
    Result := 'NN远程 requires its protected Program Files directory.';
    Exit;
  end;
  ExtractTemporaryFile('service-setup.ps1');
  ExtractTemporaryFile('vc_redist.x64.exe');
  NeedRedist := True;
  if GetPackedVersion(ExpandConstant('{tmp}\vc_redist.x64.exe'), RequiredNumber) and
      RegQueryStringValue(HKLM64, 'SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64', 'Version', InstalledVersion) then begin
    if Copy(InstalledVersion, 1, 1) = 'v' then Delete(InstalledVersion, 1, 1);
    if StrToVersion(InstalledVersion, InstalledNumber) then
      if ComparePackedVersion(InstalledNumber, RequiredNumber) >= 0 then NeedRedist := False;
  end;
  if NeedRedist then begin
    if not Exec(ExpandConstant('{tmp}\vc_redist.x64.exe'), '/install /quiet /norestart', '', SW_HIDE, ewWaitUntilTerminated, Status) or
        ((Status <> 0) and (Status <> 1638) and (Status <> 3010)) then begin
      Result := 'Microsoft Visual C++ x64 runtime installation failed: ' + IntToStr(Status);
      Exit;
    end;
    NeedsRestart := Status = 3010;
  end;
  if not ServiceAction(ExpandConstant('{tmp}\service-setup.ps1'), 'Pause', Status) or ((Status <> 0) and (Status <> 10)) then
    Result := 'Could not prepare the DeskStreamHost Windows service: ' + IntToStr(Status)
  else PriorServiceRunning := Status = 10;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var Status: Integer; Action: String;
begin
  if CurStep = ssPostInstall then begin
    SetupFailed := True;
    if WizardIsTaskSelected('localudp') then Action := 'LocalUdp' else Action := 'Restricted';
    if not ServiceAction(ExpandConstant('{app}\firewall.ps1'), Action, Status) or
        ((Status <> 0) and (Status <> 10)) then
      RaiseException('Could not configure inbound policy for the installed NN远程 media process: ' + IntToStr(Status));
    if Status = 10 then Log('Retained existing application firewall policy.');
    if WizardIsComponentSelected('hosting') then Action := 'Enable' else Action := 'Remove';
    if not ServiceAction(ExpandConstant('{tmp}\service-setup.ps1'), Action, Status) or (Status <> 0) then
      RaiseException('Could not configure the DeskStreamHost Windows service: ' + IntToStr(Status));
    if WizardIsComponentSelected('hosting\tools') then begin
      ProvisionComponent('privacy-display.ps1', 'PrivacyDisplay');
    end else if not WizardIsComponentSelected('hosting') then begin
      if not ServiceAction(ExpandConstant('{app}\lock-console.ps1'), 'Remove', Status) or (Status <> 0) then
        RaiseException('Could not remove the previous lock console.');
      if not ServiceAction(ExpandConstant('{app}\privacy-display.ps1'), 'Remove', Status) or ((Status <> 0) and (Status <> 3010)) then
        RaiseException('Could not remove the previous privacy display.');
      RebootDisplay := Status = 3010;
    end;
    RegWriteDWordValue(HKLM64, 'SOFTWARE\DeskStream\HostComponents', 'ViewerOnly', Ord(not WizardIsComponentSelected('hosting')));
    SetupFailed := False;
    FinishedInstall := True;
  end;
end;

procedure DeinitializeSetup();
var Status: Integer;
begin
  if PriorServiceRunning and not FinishedInstall then
    ServiceAction(ExpandConstant('{tmp}\service-setup.ps1'), 'Resume', Status);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var Status: Integer;
begin
  if CurUninstallStep = usUninstall then begin
    if FileExists(ExpandConstant('{app}\privacy-display.ps1')) then
      if not ServiceAction(ExpandConstant('{app}\privacy-display.ps1'), 'Remove', Status) or ((Status <> 0) and (Status <> 3010)) then
        RaiseException('Could not remove the registered NN远程 privacy output.');
    RebootDisplay := Status = 3010;
    RegDeleteKeyIncludingSubkeys(HKLM64, 'SOFTWARE\DeskStream\HostComponents');
    if FileExists(ExpandConstant('{app}\lock-console.ps1')) then
      if not ServiceAction(ExpandConstant('{app}\lock-console.ps1'), 'Remove', Status) or (Status <> 0) then
        RaiseException('Could not remove the NN远程 lock console component.');
    if not ServiceAction(ExpandConstant('{app}\service.ps1'), 'Remove', Status) or (Status <> 0) then
      RaiseException('Could not remove the DeskStreamHost Windows service.');
    if FileExists(ExpandConstant('{app}\firewall.ps1')) then
      if not ServiceAction(ExpandConstant('{app}\firewall.ps1'), 'Remove', Status) or (Status <> 0) then
        RaiseException('Could not remove the NN远程 installer media firewall rules.');
  end;
end;
