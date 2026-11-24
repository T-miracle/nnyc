[Setup]
AppId=DeskStream.Windows.x64
AppName=DeskStream
AppVersion={#AppVersion}
AppPublisher=DeskStream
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
Compression=lzma2/fast
SolidCompression=no
WizardStyle=modern
UninstallDisplayIcon={app}\desk-client.exe
CloseApplications=yes
RestartApplications=no
SetupLogging=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "chinese"; MessagesFile: "{#ChineseTranslation}"

[CustomMessages]
english.HostTask=Start DeskStream Host automatically for the signed-in Windows user
chinese.HostTask=为已登录的 Windows 用户自动启动 DeskStream 被控服务
english.HostGroup=Optional Windows service (hosting must also be enabled in DeskStream)
chinese.HostGroup=可选 Windows 服务（还需在 DeskStream 中启用被控）
english.CheckPrivacy=Check privacy display driver
chinese.CheckPrivacy=检测防窥驱动
english.PrivacyPresent=Windows detected an active, independent virtual display with a verified driver catalog.
chinese.PrivacyPresent=Windows 检测到独立启用的虚拟显示器，并已验证驱动程序目录签名。
english.PrivacyAbsent=No eligible virtual display is currently active. Install a supported signed virtual display driver, enable its separate display in Windows, then check again in DeskStream.
chinese.PrivacyAbsent=当前没有可用于防窥的虚拟显示器。请另行安装受支持的签名虚拟显示驱动，在 Windows 中启用其独立显示器，然后到 DeskStream 中重新检测。
english.PrivacyError=Windows could not check the display configuration. You can retry from DeskStream.
chinese.PrivacyError=Windows 无法检查显示配置，可在 DeskStream 中重试。

[Tasks]
Name: "host"; Description: "{cm:HostTask}"; GroupDescription: "{cm:HostGroup}"; Flags: unchecked

[Files]
Source: "{#BinaryPath}\desk-client.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinaryPath}\desk-media.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinaryPath}\desk-service.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "service.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "service.ps1"; DestName: "service-setup.ps1"; Flags: dontcopy
Source: "{#RedistPath}"; DestName: "vc_redist.x64.exe"; Flags: dontcopy
Source: "THIRD-PARTY.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "THIRD-PARTY-RUST.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "THIRD-PARTY-RUST.zip"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SdkPath}\bin\*.dll"; DestDir: "{app}\gstreamer\bin"; Flags: ignoreversion
Source: "{#SdkPath}\bin\gst-inspect-1.0.exe"; DestDir: "{app}\gstreamer\bin"; Flags: ignoreversion
Source: "{#SdkPath}\bin\gspawn-win64-helper*.exe"; DestDir: "{app}\gstreamer\bin"; Flags: ignoreversion
Source: "{#SdkPath}\lib\gstreamer-1.0\*.dll"; DestDir: "{app}\gstreamer\lib\gstreamer-1.0"; Flags: ignoreversion
Source: "{#SdkPath}\lib\gio\modules\*.dll"; DestDir: "{app}\gstreamer\lib\gio\modules"; Flags: ignoreversion
Source: "{#SdkPath}\libexec\gstreamer-1.0\gst-plugin-scanner.exe"; DestDir: "{app}\gstreamer\libexec\gstreamer-1.0"; Flags: ignoreversion
Source: "{#SdkPath}\etc\*"; DestDir: "{app}\gstreamer\etc"; Flags: recursesubdirs ignoreversion
Source: "{#SdkPath}\share\licenses\*"; DestDir: "{app}\gstreamer\share\licenses"; Flags: recursesubdirs ignoreversion
Source: "{#SdkPath}\share\gstreamer-1.0\presets\*"; DestDir: "{app}\gstreamer\share\gstreamer-1.0\presets"; Flags: recursesubdirs ignoreversion skipifsourcedoesntexist
Source: "{#SdkPath}\share\versions.txt"; DestDir: "{app}\gstreamer\share"; Flags: ignoreversion

[Icons]
Name: "{commonprograms}\DeskStream"; Filename: "{app}\desk-client.exe"; WorkingDir: "{app}"

[UninstallDelete]
Type: files; Name: "{app}\startup-status.json"

[Code]
var
  PriorServiceRunning: Boolean;
  FinishedInstall: Boolean;
  PrivacyButton: TNewButton;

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

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Status: Integer;
  InstalledVersion: String;
  RequiredNumber, InstalledNumber: Int64;
  NeedRedist: Boolean;
begin
  Result := '';
  if CompareText(ExpandFileName(ExpandConstant('{app}')), ExpandConstant('{autopf64}\DeskStream')) <> 0 then begin
    Result := 'DeskStream requires its protected Program Files directory.';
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
    if WizardIsTaskSelected('host') then Action := 'Enable' else Action := 'Remove';
    if not ServiceAction(ExpandConstant('{tmp}\service-setup.ps1'), Action, Status) or (Status <> 0) then
      RaiseException('Could not configure the DeskStreamHost Windows service: ' + IntToStr(Status));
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
  if CurUninstallStep = usUninstall then
    if not ServiceAction(ExpandConstant('{app}\service.ps1'), 'Remove', Status) or (Status <> 0) then
      RaiseException('Could not remove the DeskStreamHost Windows service.');
end;
