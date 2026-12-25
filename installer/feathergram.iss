; Builds feathergram-setup.exe with Inno Setup 6, which also makes the uninstaller:
;   cargo build --release
;   iscc installer\feathergram.iss
#define Version ReadIni(SourcePath + "..\Cargo.toml", "package", "version")
#ifndef Exe
  #define Exe "..\target\release\feathergram.exe"
#endif

[Setup]
AppId={{6E0B1F0C-5D0B-4B53-9C0E-7F0A3C6D2B91}
AppName=Feathergram
AppVersion={#Version}
AppVerName=Feathergram {#Version}
; The app creates this while it runs. Killing it would lose what is being typed.
AppMutex=Feathergram
; For this Windows account only, so no administrator is needed.
PrivilegesRequired=lowest
DefaultDirName={autopf}\Feathergram
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
SetupIconFile=feathergram.ico
UninstallDisplayIcon={app}\feathergram.ico
WizardStyle=modern
OutputDir=..
OutputBaseFilename=feathergram-setup

[Files]
Source: "{#Exe}"; DestDir: "{app}"; DestName: "feathergram.exe"; Flags: ignoreversion
Source: "feathergram.ico"; DestDir: "{app}"

[Icons]
Name: "{autoprograms}\Feathergram"; Filename: "{app}\feathergram.exe"; IconFilename: "{app}\feathergram.ico"

[Registry]
; The app writes this itself for its notifications.
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\TgClient"; ValueType: none; Flags: uninsdeletekey
; Written by "Start with Windows" in the app's menu.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "Feathergram"; ValueType: none; Flags: uninsdeletevalue

[Run]
Filename: "{app}\feathergram.exe"; Description: "Start Feathergram"; Flags: nowait postinstall skipifsilent

[Code]
procedure CurUninstallStepChanged(Step: TUninstallStep);
var
  Data: String;
begin
  Data := GetEnv('USERPROFILE') + '\.tg-client';
  if (Step = usPostUninstall) and DirExists(Data) and not UninstallSilent then
    if MsgBox('Also delete your login and API key from this computer?' + #13#10 + #13#10 +
      'Choose No to stay logged in if you install Feathergram again.',
      mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
      DelTree(Data, True, True, True);
end;
