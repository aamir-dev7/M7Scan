; M7Scan Windows Installer Script (Inno Setup 6)
#ifndef MyAppVersion
  #define MyAppVersion "0.1.1"
#endif

[Setup]
AppId={{8E6B3A4D-7F12-4C5E-9A2B-3D4E5F6A7B8C}}
AppName=M7Scan
AppVersion={#MyAppVersion}
AppVerName=M7Scan {#MyAppVersion}
AppPublisher=aamir-dev7
AppPublisherURL=https://github.com/aamir-dev7/M7Scan
AppSupportURL=https://github.com/aamir-dev7/M7Scan/issues
AppUpdatesURL=https://github.com/aamir-dev7/M7Scan/releases
DefaultDirName={autopf}\M7Scan
DefaultGroupName=M7Scan
DisableProgramGroupPage=auto
LicenseFile=..\LICENSE-MIT
OutputDir=..\dist
OutputBaseFilename=M7Scan-v{#MyAppVersion}-Setup-x64
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
UninstallDisplayIcon={app}\m7scan.exe
CloseApplications=yes
RestartApplications=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "..\target\x86_64-pc-windows-msvc\release\m7scan.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\M7Scan"; Filename: "{app}\m7scan.exe"
Name: "{group}\{cm:UninstallProgram,M7Scan}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\M7Scan"; Filename: "{app}\m7scan.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\m7scan.exe"; Description: "{cm:LaunchProgram,M7Scan}"; Flags: nowait postinstall skipifsilent
