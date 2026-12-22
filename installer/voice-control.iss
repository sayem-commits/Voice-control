; VoiceControl — Inno Setup 6 installer script.
;
; Build (see scripts/build-installer.ps1 or .github/workflows/build.yml):
;   ISCC installer\voice-control.iss /DBuildDir=<abs path to staging> /DMyAppVersion=0.1.0
;
; The staging directory (produced by scripts/stage-bundle.ps1) must contain:
;   voice-control.exe            (cargo build --release --features windows-live)
;   libvosk.dll                  (from vosk-win64-0.3.45.zip, via scripts/get-runtime.ps1)
;   libgcc_s_seh-1.dll           (MinGW runtime shipped in that zip)
;   libstdc++-6.dll              (MinGW runtime shipped in that zip)
;   libwinpthread-1.dll          (MinGW runtime shipped in that zip)
;   vc_redist.x64.exe            (Microsoft VC++ 2015-2022 redistributable payload)
;   config.toml                  (from config.example.toml; preserved on upgrade)
;   models\vosk-model-small-en-us-0.15\*   (optional component, ~40 MB)
;
; Exact versions/hashes: docs/BUNDLING.md. Models and DLLs are never in git.

#ifndef MyAppVersion
  #define MyAppVersion "0.1.0"
#endif
#ifndef BuildDir
  #define BuildDir "staging"
#endif

#define MyAppName "VoiceControl"
#define MyAppExe "voice-control.exe"
#define MyAppPublisher "VoiceControl contributors"

[Setup]
AppId={{B3F7A1C9-4E2D-4A6B-8D5E-1F2A3B4C5D6E}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL=https://github.com/sayem-commits/Voice-control
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 10 1809 (build 17763) or later, 64-bit only.
MinVersion=10.0.17763
OutputDir=..\dist-installer
OutputBaseFilename=VoiceControl-Setup-{#MyAppVersion}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
UninstallDisplayIcon={app}\{#MyAppExe}
VersionInfoVersion={#MyAppVersion}.0
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription={#MyAppName} installer

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Shortcuts:"

[Components]
Name: "main"; Description: "VoiceControl application (required)"; Types: full compact; Flags: fixed
Name: "model"; Description: "Speech model vosk-model-small-en-us-0.15 (~40 MB, Apache-2.0). Optional: the app works once a model is present; download later with scripts/get-model.ps1"; Types: full

[Files]
; Application + Vosk runtime DLLs (must sit next to the exe; see BUNDLING.md).
Source: "{#BuildDir}\{#MyAppExe}"; DestDir: "{app}"; Flags: ignoreversion; Components: main
Source: "{#BuildDir}\libvosk.dll"; DestDir: "{app}"; Flags: ignoreversion; Components: main
Source: "{#BuildDir}\libgcc_s_seh-1.dll"; DestDir: "{app}"; Flags: ignoreversion; Components: main
Source: "{#BuildDir}\libstdc++-6.dll"; DestDir: "{app}"; Flags: ignoreversion; Components: main
Source: "{#BuildDir}\libwinpthread-1.dll"; DestDir: "{app}"; Flags: ignoreversion; Components: main
; User configuration: install once, never overwrite on upgrade.
Source: "{#BuildDir}\config.toml"; DestDir: "{app}"; Flags: onlyifdoesntexist; Components: main
; Optional speech model (kept out of git; fetched by scripts/get-model.ps1).
Source: "{#BuildDir}\models\vosk-model-small-en-us-0.15\*"; DestDir: "{app}\models\vosk-model-small-en-us-0.15"; Flags: recursesubdirs createallsubdirs ignoreversion; Components: model
; VC++ runtime payload: extracted to {tmp}, executed from [Run] below.
Source: "{#BuildDir}\vc_redist.x64.exe"; DestDir: "{tmp}"; Flags: deleteafterinstall; Components: main

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExe}"; WorkingDir: "{app}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExe}"; WorkingDir: "{app}"; Tasks: desktopicon

[Run]
Filename: "{tmp}\vc_redist.x64.exe"; Description: "Installing the Microsoft Visual C++ 2015-2022 runtime (required)…"; Parameters: "/install /quiet /norestart"; Flags: waituntilterminated; StatusMsg: "Installing Microsoft Visual C++ runtime…"
Filename: "{app}\{#MyAppExe}"; Description: "{cm:LaunchProgram,{#MyAppName}}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; Logs folder inside the install dir (the persistent audit log lives in
; %LOCALAPPDATA%\VoiceControl and is intentionally kept after uninstall).
Type: filesandordirs; Name: "{app}\logs"
