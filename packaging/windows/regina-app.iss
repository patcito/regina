; The Windows desktop app's installer, regina-app-windows-x86_64-setup.exe
; (Inno Setup 6; scripts/windows/package-app.sh runs ISCC with these defines):
;
;   REGINA_APP_DIR      the app folder Exact packaged (the .exe, regina_tsnet.dll, its DLLs, assets)
;   REGINA_APP_EXE      the app executable's file name in that folder
;   REGINA_APP_VERSION  the release (0.1.40)
;   REGINA_CORE_EXE     optional: regina-core.exe of the same release; when given,
;                       the installer runs `regina-core.exe __setup`, which installs
;                       the core and rgn.exe per user (%LOCALAPPDATA%\Programs\regina-core)
;                       and puts it on the user PATH, where the app finds it
;   REGINA_OUT_DIR      where the setup exe is written
;
; Per user, no admin rights: %LOCALAPPDATA%\Programs\Regina, a Start menu
; shortcut, an uninstaller. Unsigned: SmartScreen warns on the first run.

#define AppDir GetEnv("REGINA_APP_DIR")
#define AppExe GetEnv("REGINA_APP_EXE")
#define AppVersion GetEnv("REGINA_APP_VERSION")
#define CoreExe GetEnv("REGINA_CORE_EXE")
#define OutDir GetEnv("REGINA_OUT_DIR")

#if AppDir == "" || AppExe == "" || AppVersion == "" || OutDir == ""
  #error REGINA_APP_DIR, REGINA_APP_EXE, REGINA_APP_VERSION and REGINA_OUT_DIR must be set
#endif

[Setup]
AppId={{6C1F3E0A-3B5D-4E52-9A7B-2E4D8F1C9B71}
AppName=Regina
AppVersion={#AppVersion}
AppVerName=Regina {#AppVersion}
AppPublisher=Regina
AppPublisherURL=https://github.com/patcito/regina
AppSupportURL=https://github.com/patcito/regina/issues
DefaultDirName={localappdata}\Programs\Regina
DefaultGroupName=Regina
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutDir}
OutputBaseFilename=regina-app-windows-x86_64-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName=Regina
CloseApplications=yes

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#AppDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
#if CoreExe != ""
Source: "{#CoreExe}"; DestDir: "{tmp}"; DestName: "regina-core.exe"; Flags: deleteafterinstall
#endif

[Icons]
Name: "{autoprograms}\Regina"; Filename: "{app}\{#AppExe}"; WorkingDir: "{app}"
Name: "{autodesktop}\Regina"; Filename: "{app}\{#AppExe}"; WorkingDir: "{app}"; Tasks: desktopicon

[Run]
#if CoreExe != ""
Filename: "{tmp}\regina-core.exe"; Parameters: "__setup"; StatusMsg: "Installing regina-core..."; Flags: runhidden waituntilterminated
#endif
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,Regina}"; WorkingDir: "{app}"; Flags: nowait postinstall skipifsilent
