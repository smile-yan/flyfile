; Inno Setup 安装脚本
; 通过命令行传入版本与目录：
;   ISCC.exe /DMyAppVersion=0.1.0 /DStageDir=stage /DOutputDir=dist packaging\windows\installer.iss

#ifndef MyAppVersion
  #define MyAppVersion "0.1.0"
#endif
#ifndef StageDir
  #define StageDir "stage"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif

#define MyAppName "FlyFile"
#define MyAppPublisher "smile-yan"
#define MyAppURL "https://github.com/smile-yan/flyfile"
#define MyAppExeName "flyfile.exe"

[Setup]
AppId={{A7E4C9F2-6B3D-4E8A-9C1F-2D5B8E0F3A6C}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
DefaultDirName={autopf}\FlyFile
DefaultGroupName=FlyFile
AllowNoIcons=yes
OutputDir={#OutputDir}
OutputBaseFilename=FlyFile-{#MyAppVersion}-windows-x86_64-setup
SetupIconFile=..\icon.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
ChangesEnvironment=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "addtopath"; Description: "Add FlyFile to PATH (use flyfile from terminal)"; GroupDescription: "Command line integration:"

[Files]
Source: "{#StageDir}\flyfile.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\cloudflared.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\FlyFile"; Filename: "{app}\{#MyAppExeName}"
Name: "{group}\Uninstall FlyFile"; Filename: "{uninstallexe}"
Name: "{autodesktop}\FlyFile"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Code]
const
  EnvironmentKey = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';

function PathContains(const PathValue, Dir: string): Boolean;
begin
  Result := Pos(';' + Uppercase(Dir) + ';', ';' + Uppercase(PathValue) + ';') > 0;
end;

procedure AddToPath(const Dir: string);
var
  PathValue: string;
begin
  if not RegQueryExpandStringValue(HKEY_LOCAL_MACHINE, EnvironmentKey, 'Path', PathValue) then
    PathValue := '';
  if not PathContains(PathValue, Dir) then
  begin
    if (Length(PathValue) > 0) and (PathValue[Length(PathValue)] <> ';') then
      PathValue := PathValue + ';';
    RegWriteExpandStringValue(HKEY_LOCAL_MACHINE, EnvironmentKey, 'Path', PathValue + Dir);
  end;
end;

procedure RemoveFromPath(const Dir: string);
var
  PathValue, Remaining, Item, NewPath: string;
  P: Integer;
begin
  if not RegQueryExpandStringValue(HKEY_LOCAL_MACHINE, EnvironmentKey, 'Path', PathValue) then
    exit;
  Remaining := PathValue;
  NewPath := '';
  while Remaining <> '' do
  begin
    P := Pos(';', Remaining);
    if P = 0 then
    begin
      Item := Remaining;
      Remaining := '';
    end
    else
    begin
      Item := Copy(Remaining, 1, P - 1);
      Delete(Remaining, 1, P);
    end;
    if (Item <> '') and (Uppercase(Item) <> Uppercase(Dir)) then
    begin
      if NewPath <> '' then
        NewPath := NewPath + ';';
      NewPath := NewPath + Item;
    end;
  end;
  RegWriteExpandStringValue(HKEY_LOCAL_MACHINE, EnvironmentKey, 'Path', NewPath);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('addtopath') then
    AddToPath(ExpandConstant('{app}'));
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    RemoveFromPath(ExpandConstant('{app}'));
end;
