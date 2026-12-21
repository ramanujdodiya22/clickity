; Inno Setup script for the Clickity Windows installer (Clickity-windows-x64.exe).
; Build:  iscc /DAppVersion=1.0.0 /DSourceDir=..\..\target\release installer\windows\clickity.iss
#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\..\target\release"
#endif

[Setup]
AppId={{B7A6E2F4-3C1D-4F7B-9A52-6C0E8D1F4A93}
AppName=Clickity
AppVersion={#AppVersion}
AppPublisher=Clickity
DefaultDirName={autopf}\Clickity
DefaultGroupName=Clickity
UninstallDisplayIcon={app}\clickity.exe
SetupIconFile=..\..\assets\clickity-icon.ico
OutputDir=..\..
OutputBaseFilename=Clickity-windows-x64
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Installs for the current user without an admin prompt; the user can still pick "all users".
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
DisableProgramGroupPage=yes
CloseApplications=yes

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; Flags: unchecked

[Files]
Source: "{#SourceDir}\clickity.exe"; DestDir: "{app}"; Flags: ignoreversion
; Built-in sound packs, listed in the app's pack drop-down.
Source: "..\..\assets\*.zip"; DestDir: "{app}\sounds"; Flags: ignoreversion

[Icons]
Name: "{group}\Clickity"; Filename: "{app}\clickity.exe"
Name: "{autodesktop}\Clickity"; Filename: "{app}\clickity.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\clickity.exe"; Description: "Launch Clickity"; Flags: nowait postinstall
