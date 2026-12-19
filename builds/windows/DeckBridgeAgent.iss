#ifndef AppVersion
#define AppVersion "3.0.0"
#endif
[Setup]
AppId=DeckBridge
AppName=DeckBridge
AppVersion={#AppVersion}
VersionInfoVersion={#AppVersion}.0
VersionInfoProductTextVersion={#AppVersion}
AppPublisher=JUANES545
AppPublisherURL=https://github.com/JUANES545/DeckBridgeAgent
AppUpdatesURL=https://github.com/JUANES545/DeckBridgeAgent/releases
DefaultDirName={userappdata}\DeckBridge
DefaultGroupName=DeckBridge
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
AppMutex=DeckBridgeAgentMutex,DeckBridgeEditorMutex
CloseApplications=no
RestartApplications=no
OutputDir=..\..
OutputBaseFilename=DeckBridgeAgent-v{#AppVersion}-Windows-Setup
SetupIconFile=DeckBridge.ico
UninstallDisplayIcon={app}\DeckBridge.exe
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"

[Files]
Source: "..\..\dist\DeckBridge\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked
Name: "autostart"; Description: "Start DeckBridge when you sign in"; Flags: unchecked

[Icons]
Name: "{group}\DeckBridge"; Filename: "{app}\DeckBridge.exe"; IconFilename: "{app}\DeckBridge.ico"
Name: "{userdesktop}\DeckBridge"; Filename: "{app}\DeckBridge.exe"; IconFilename: "{app}\DeckBridge.ico"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "DeckBridge"; ValueData: """{app}\DeckBridge.exe"" --tray"; Flags: uninsdeletevalue; Tasks: autostart
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "DeckBridge"; Flags: deletevalue; Tasks: not autostart

[Run]
Filename: "{app}\DeckBridge.exe"; Description: "{cm:LaunchProgram,DeckBridge}"; Flags: nowait postinstall skipifsilent
