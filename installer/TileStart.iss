; TileStart 安装脚本（Inno Setup 6）
; 通常由仓库根目录的 build.ps1 调用：
;   iscc /DAppVersion=1.0.0 /DSourceDir=..\publish /DOutputDir=..\dist installer\TileStart.iss

#ifndef AppVersion
  #define AppVersion "1.0.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\publish"
#endif
#ifndef OutputDir
  #define OutputDir "..\dist"
#endif

#define AppName "TileStart"
#define AppExe  "TileStart.exe"

[Setup]
AppId={{6C1E7F0A-3B52-4E8D-9A41-2F7D5C8B1E93}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=TileStart contributors
VersionInfoVersion={#AppVersion}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
; 默认按当前用户安装（无需管理员），安装时可选择为所有用户安装
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputDir={#OutputDir}
OutputBaseFilename={#AppName}-{#AppVersion}-win-x64-setup
SetupIconFile=..\assets\app.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "chinesesimplified"; MessagesFile: "Languages\ChineseSimplified.isl"
Name: "chinesetraditional"; MessagesFile: "Languages\ChineseTraditional.isl"

[CustomMessages]
english.SettingsShortcut=Settings
chinesesimplified.SettingsShortcut=设置
chinesetraditional.SettingsShortcut=設定

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "autostart"; Description: "{cm:AutoStartProgram,{#AppName}}"; GroupDescription: "{cm:AutoStartProgramGroupDescription}"

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{group}\{#AppName} {cm:SettingsShortcut}"; Filename: "{app}\{#AppExe}"; Parameters: "--settings"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Registry]
; 与程序内“开机自动启动”开关使用同一个注册表值
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "TileStart"; ValueData: """{app}\{#AppExe}"" --background"; Tasks: autostart; Flags: uninsdeletevalue
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "TileStart"; Flags: dontcreatekey uninsdeletevalue
; 卸载时一并清理程序内添加的资源管理器右键菜单
Root: HKCU; Subkey: "Software\Classes\exefile\shell\TileStartPin"; Flags: dontcreatekey uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\lnkfile\shell\TileStartPin"; Flags: dontcreatekey uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Directory\shell\TileStartPin"; Flags: dontcreatekey uninsdeletekey

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent
; 程序内一键更新（/UPDATE=1）：静默安装完成后以原用户身份重新启动
Filename: "{app}\{#AppExe}"; Parameters: "--background"; Flags: nowait runasoriginaluser skipifnotsilent; Check: IsAppUpdate

[UninstallRun]
; 清理程序创建的登录计划任务（见 Services.cs 的 LogonTask）
Filename: "{app}\{#AppExe}"; Parameters: "--remove-logon-task"; Flags: runhidden; RunOnceId: "RemoveLogonTask"

[Code]
var
  RestoreNeeded: Boolean;

{ 由 TileStart 的"安装更新"启动（见 Updater.cs） }
function IsAppUpdate(): Boolean;
begin
  Result := ExpandConstant('{param:UPDATE|0}') = '1';
end;

procedure KillTileStart();
var
  ResultCode: Integer;
begin
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM {#AppExe}', '', SW_HIDE,
       ewWaitUntilTerminated, ResultCode);
  Sleep(300);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  KillTileStart();
  RestoreNeeded := IsAppUpdate();
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    RestoreNeeded := False;
end;

{ 更新中途取消或失败：旧版本已被结束，重新启动它 }
procedure DeinitializeSetup();
var
  ResultCode: Integer;
begin
  if RestoreNeeded and FileExists(ExpandConstant('{app}\{#AppExe}')) then
    ExecAsOriginalUser(ExpandConstant('{app}\{#AppExe}'), '--background', '', SW_SHOWNORMAL,
                       ewNoWait, ResultCode);
end;

function InitializeUninstall(): Boolean;
begin
  KillTileStart();
  Result := True;
end;
