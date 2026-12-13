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

[Code]
var
  PreviousLauncher, PreviousDigest, LiveLauncher: String;
  UpgradeResult: Integer;

function MoveFileEx(Src, Dest: String; Flags: LongWord): Boolean;
  external 'MoveFileExW@kernel32.dll stdcall';
function OpenProcess(Access: LongWord; InheritHandle: Boolean; ProcessId: LongWord): THandle;
  external 'OpenProcess@kernel32.dll stdcall';
function WaitForSingleObject(Handle: THandle; Timeout: LongWord): LongWord;
  external 'WaitForSingleObject@kernel32.dll stdcall';
function CloseHandle(Handle: THandle): Boolean;
  external 'CloseHandle@kernel32.dll stdcall';

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  PID: Integer;
  H: THandle;
  RegisteredDir, Recovery: String;
begin
  Result := '';
  PID := StrToIntDef(ExpandConstant('{param:CL2PARENT|0}'), 0);
  if PID <= 0 then Exit; { Ordinary interactive and unattended installs are unchanged. }
  if not WizardSilent or IsAdmin then begin
    Result := 'Atualize o launcher como usuário comum pelo próprio aplicativo.';
    Exit;
  end;
  if not RegQueryStringValue(HKCU, 'Software\CostaLivre2\Launcher', 'InstallDir', RegisteredDir)
    or (CompareText(RegisteredDir, ExpandConstant('{app}')) <> 0) then begin
    Result := 'Não foi possível confirmar a pasta da instalação anterior.';
    Exit;
  end;
  H := OpenProcess($00100000, False, LongWord(PID));
  if H <> 0 then begin
    try
      if WaitForSingleObject(H, 15000) <> 0 then begin
        Result := 'Feche o launcher antes de aplicar a atualização.';
        Exit;
      end;
    finally
      CloseHandle(H);
    end;
  end;
  LiveLauncher := AddBackslash(RegisteredDir) + 'CostaLivre2-Launcher.exe';
  Recovery := LiveLauncher + '.previous-' + IntToStr(PID);
  try
    { Preserve a recoverable copy on the same volume. Never overwrite an older backup. }
    if (PreviousLauncher = '') then begin
      if not CopyFile(LiveLauncher, Recovery, True) then begin
        Result := 'Não consegui reservar uma cópia de recuperação. Confira o espaço em disco.';
        Exit;
      end;
      PreviousLauncher := Recovery;
      PreviousDigest := GetSHA256OfFile(PreviousLauncher);
    end;
    if (PreviousLauncher <> Recovery) or (PreviousDigest = '')
      or (GetSHA256OfFile(Recovery) <> PreviousDigest)
      or (GetSHA256OfFile(LiveLauncher) <> PreviousDigest) then
      Result := 'A cópia de segurança não corresponde ao launcher instalado.';
  except
    Result := 'Não foi possível verificar a cópia de segurança.';
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Code: Integer;
  Verified, Recovered: Boolean;
begin
  if (CurStep <> ssPostInstall) or (PreviousLauncher = '') then Exit;
  Verified := False;
  try
    { The supervisor starts the installed UI, waits for its first UI tick plus a
      grace period, and terminates its own unsuccessful child before returning. }
    if Exec(LiveLauncher, '--verify-launcher-update {#LauncherVer}', ExpandConstant('{app}'),
        SW_HIDE, ewWaitUntilTerminated, Code) then
      Verified := Code = 0;
  except
    Verified := False;
  end;
  if Verified then begin
    if not DeleteFile(PreviousLauncher) then Log('Backup preservado; arquivo em uso.');
    Exit;
  end;
  Recovered := False;
  try
    if GetSHA256OfFile(PreviousLauncher) = PreviousDigest then
      { MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH; no deletion of live first. }
      Recovered := MoveFileEx(PreviousLauncher, LiveLauncher, $9);
  except
    Recovered := False;
  end;
  if Recovered then begin
    UpgradeResult := 41;
    SuppressibleMsgBox('A nova versão não abriu. O executável anterior foi restaurado. Abra o launcher novamente.',
        mbError, MB_OK, IDOK);
  end else begin
    UpgradeResult := 42;
    SuppressibleMsgBox('A nova versão não abriu e a recuperação não pôde ser confirmada. Verifique a cópia em: ' + PreviousLauncher,
        mbError, MB_OK, IDOK);
  end;
end;

function GetCustomSetupExitCode: Integer;
begin
  Result := UpgradeResult;
end;
