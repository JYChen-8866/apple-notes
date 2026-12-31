; Inno Setup installer for Apple Notes (Windows x64).
; Build after packaging/package-windows.sh has staged dist/AppleNotes-Windows-x64:
;   ISCC.exe /DAppVersion=0.1.1 packaging\windows\installer.iss
#ifndef AppVersion
  #define AppVersion "0.1.1"
#endif
#define AppName "Apple Notes"
#define AppExe "apple-notes.exe"

[Setup]
AppId={{6B1E4C7A-2F0D-4D7E-9B7A-3D2F5C8A1E90}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppName}
DefaultDirName={autopf}\Apple Notes
DefaultGroupName=Apple Notes
DisableProgramGroupPage=yes
OutputDir=..\..\dist
OutputBaseFilename=AppleNotes-Setup-{#AppVersion}-x64
SetupIconFile=app.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ShowLanguageDialog=auto

[Languages]
Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\..\dist\AppleNotes-Windows-x64\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{group}\Apple Notes"; Filename: "{app}\{#AppExe}"; IconFilename: "{app}\{#AppExe}"
Name: "{group}\卸载 Apple Notes"; Filename: "{uninstallexe}"
Name: "{autodesktop}\Apple Notes"; Filename: "{app}\{#AppExe}"; IconFilename: "{app}\{#AppExe}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,Apple Notes}"; Flags: nowait postinstall skipifsilent
