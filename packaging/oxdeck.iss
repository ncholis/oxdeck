; ISCC /DVersion=0.1.0 /DBinDir=C:\path\to\target\release packaging\oxdeck.iss
#ifndef Version
  #error Pass /DVersion
#endif
#ifndef BinDir
  #define BinDir "..\target\release"
#endif

[Setup]
AppId={{6E0B2C53-3D0E-4C7B-9B62-5B1B1F0F7A41}
AppName=Oxdeck
AppVersion={#Version}
AppPublisher=ncholis
DefaultDirName={autopf}\Oxdeck
DefaultGroupName=Oxdeck
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputBaseFilename=oxdeck-{#Version}-setup
SetupIconFile=..\crates\oxdeck-ui\assets\oxdeck.ico
UninstallDisplayIcon={app}\oxdeck-ui.exe
WizardStyle=modern

[Tasks]
Name: desktopicon; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "{#BinDir}\oxdeck-ui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\oxdeck.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Oxdeck"; Filename: "{app}\oxdeck-ui.exe"
Name: "{autodesktop}\Oxdeck"; Filename: "{app}\oxdeck-ui.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\oxdeck-ui.exe"; Description: "{cm:LaunchProgram,Oxdeck}"; Flags: nowait postinstall skipifsilent
