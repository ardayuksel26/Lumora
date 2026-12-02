; Inno Setup script for the Lumora Windows installer.
; Build with:  powershell -File scripts\build-installer.ps1
; Output:      dist\LumoraSetup-<version>.exe

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#ifndef VCRedistDir
  #error VCRedistDir must be passed by scripts\build-installer.ps1
#endif

#define Root ".."

[Setup]
AppId={{6B0E2C1F-4A7D-4E9B-9C3A-1F2D5E8A7B40}
AppName=Lumora
AppVersion={#AppVersion}
AppPublisher=Lumora
DefaultDirName={localappdata}\Programs\Lumora
DefaultGroupName=Lumora
DisableProgramGroupPage=yes
DisableDirPage=yes
; One-click: no language prompt, no welcome/ready pages; installs right away.
ShowLanguageDialog=no
DisableWelcomePage=yes
DisableReadyPage=yes
; Per-user install: no admin prompt.
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#Root}\dist
OutputBaseFilename=LumoraSetup-{#AppVersion}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
SetupIconFile={#Root}\assets\lumora.ico
UninstallDisplayIcon={app}\lumora.exe
CloseApplications=yes

[Languages]
Name: "turkish"; MessagesFile: "compiler:Languages\Turkish.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Files]
Source: "{#Root}\target\release\lumora.exe"; DestDir: "{app}"; Flags: ignoreversion
; FFmpeg shared libraries (LGPL) loaded at runtime.
Source: "{#Root}\third_party\ffmpeg\bin\*.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Root}\third_party\ffmpeg\LICENSE.txt"; DestDir: "{app}\licenses"; DestName: "FFmpeg-LICENSE.txt"
; App-local MSVC runtime so the friend doesn't need the VC++ Redistributable.
Source: "{#VCRedistDir}\*.dll"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Lumora"; Filename: "{app}\lumora.exe"
Name: "{group}\{cm:UninstallProgram,Lumora}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\Lumora"; Filename: "{app}\lumora.exe"

[Run]
; No skipifsilent: a silent auto-update (see src/update.rs) must relaunch the app too.
Filename: "{app}\lumora.exe"; Description: "{cm:LaunchProgram,Lumora}"; Flags: nowait postinstall
