#define LauncherVer GetEnv("CL2_PACKAGING_VERSION")
#if LauncherVer == ""
  #error CL2_PACKAGING_VERSION is missing
#endif
[Setup]
AppId={{7C12EBA1-E37E-4962-A209-A9CE26AE3486}
AppName=Costa Livre 2 Launcher
AppVersion={#LauncherVer}
DefaultDirName={localappdata}\Programs\CostaLivre2Launcher
DefaultGroupName=Costa Livre 2
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
CloseApplications=yes
CloseApplicationsFilter=CostaLivre2-Launcher.exe
RestartApplications=no
UsePreviousAppDir=yes
OutputDir=..
OutputBaseFilename=CostaLivre2-Launcher-Setup-x64
UninstallDisplayIcon={app}\CostaLivre2-Launcher.exe
SetupIconFile=..\assets\costa-livre-2.ico
WizardStyle=modern
Compression=lzma2
SolidCompression=yes

[Languages]
Name: "brazilianportuguese"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"

[Tasks]
Name: "desktopicon"; Description: "Criar atalho na área de trabalho"; GroupDescription: "Atalhos adicionais:"; Flags: unchecked

[Files]
Source: "..\target\release\costa-livre-launcher.exe"; DestDir: "{app}"; DestName: "CostaLivre2-Launcher.exe"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Registry]
Root: HKCU; Subkey: "Software\Classes\costalivre2"; ValueType: string; ValueData: "URL:Costa Livre 2"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\costalivre2"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\costalivre2\shell\open\command"; ValueType: string; ValueData: """{app}\CostaLivre2-Launcher.exe"" ""%1"""
Root: HKCU; Subkey: "Software\CostaLivre2\Launcher"; ValueType: string; ValueName: "InstallDir"; ValueData: "{app}"; Flags: uninsdeletekeyifempty uninsdeletevalue

[Icons]
Name: "{userprograms}\Costa Livre 2 Launcher"; Filename: "{app}\CostaLivre2-Launcher.exe"; WorkingDir: "{app}"; IconFilename: "{app}\CostaLivre2-Launcher.exe"; IconIndex: 0
Name: "{userdesktop}\Costa Livre 2 Launcher"; Filename: "{app}\CostaLivre2-Launcher.exe"; WorkingDir: "{app}"; Tasks: desktopicon; IconFilename: "{app}\CostaLivre2-Launcher.exe"; IconIndex: 0

[Run]
Filename: "{app}\CostaLivre2-Launcher.exe"; Description: "Abrir Costa Livre 2 Launcher"; Flags: postinstall nowait skipifsilent

Filename: "{app}\CostaLivre2-Launcher.exe"; Flags: nowait skipifnotsilent; Check: IsLauncherUpdate

[Code]
function OpenProcess(Access: LongWord; InheritHandle: Boolean; ProcessId: LongWord): THandle;
  external 'OpenProcess@kernel32.dll stdcall';
function WaitForSingleObject(Handle: THandle; Timeout: LongWord): LongWord;
  external 'WaitForSingleObject@kernel32.dll stdcall';
function CloseHandle(Handle: THandle): Boolean;
  external 'CloseHandle@kernel32.dll stdcall';

function IsLauncherUpdate: Boolean;
begin
  Result := StrToIntDef(ExpandConstant('{param:CL2PARENT|0}'), 0) > 0;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  PID: Integer;
  H: THandle;
begin
  Result := '';
  PID := StrToIntDef(ExpandConstant('{param:CL2PARENT|0}'), 0);
  if PID <= 0 then Exit;
  H := OpenProcess($00100000, False, LongWord(PID));
  if H = 0 then Exit;
  try
    if WaitForSingleObject(H, 15000) <> 0 then
      Result := 'Feche o launcher antes de aplicar a atualização.';
  finally
    CloseHandle(H);
  end;
end;
