; Inno Setup script for MD Hearts (v2, eframe build). Requires Inno Setup 6.3 or newer.
;
; Build the binaries first, then compile from the repository root:
;   cargo build --release -p hearts-gui -p hearts-cli
;   iscc installers\Hearts.iss
;
; Overridable defines (the release workflow passes these):
;   /DMyAppVersion=2.0.0          version shown in Add/Remove Programs and the file name
;   /DSourceDir=..\target\release folder holding mdhearts.exe and mdhearts-cli.exe
;   /O<dir>                       output folder (default: installers\Output)

#ifndef MyAppVersion
  #define MyAppVersion "2.0.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\target\release"
#endif

#define MyAppName "MD Hearts"
#define MyAppPublisher "0x4D44 Software"
#define MyAppURL "https://github.com/0x4D44/mdhearts"
#define MyAppExeName "mdhearts.exe"
#define MyCliExeName "mdhearts-cli.exe"
#define MyAppIco "..\packaging\icons\mdhearts.ico"

[Setup]
; Keep the v1 AppId byte-for-byte (including the trailing "}}") so the v2 installer
; recognises and upgrades an existing v1 install. "{{" escapes a literal "{".
AppId={{D84911D5-DCFD-4FEE-A3EB-E550C592040C}}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
OutputDir=Output
OutputBaseFilename=mdhearts-{#MyAppVersion}-windows-x64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
SetupIconFile={#MyAppIco}
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceDir}\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\{#MyCliExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion isreadme skipifsourcedoesntexist

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Comment: "Play {#MyAppName}"
Name: "{group}\{cm:UninstallProgram,{#MyAppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#MyAppName}}"; Flags: nowait postinstall skipifsilent
