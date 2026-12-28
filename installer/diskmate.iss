; Inno Setup script for diskmate-v<version>-setup.exe.
;
; Built by .github/workflows/release.yml. To build it locally after
; `cargo build --release -p diskmate -p diskmate-helper`, run from the repository root:
;
;   ISCC.exe /DVersion=0.2.0-preview.1 /Odist installer\diskmate.iss
;
; /DBinDir=<absolute path> picks another folder for the built exe files.
;
; The installer installs for all users into C:\Program Files\diskmate and
; asks for administrator rights (UAC). diskmate starts its helper
; diskmate-helper.exe as administrator, so both must sit in a folder only
; administrators can change; that is why there is no per-user install and
; no choice of folder in the wizard.

#ifndef Version
  #error Pass the version with /DVersion=X.Y.Z
#endif
; VersionInfoVersion takes numbers only: 0.2.0-preview.1 becomes 0.2.0.0.
#if Pos("-", Version) > 0
  #define NumericVersion Copy(Version, 1, Pos("-", Version) - 1) + ".0"
#else
  #define NumericVersion Version + ".0"
#endif
; SourcePath is the folder of this script.
#define RepoDir AddBackslash(SourcePath) + ".."
#ifndef BinDir
  #define BinDir RepoDir + "\target\release"
#endif

[Setup]
; Never change AppId: Windows uses it to find an existing installation for
; upgrades and for "Apps and features".
AppId={{6F1C2A9E-4D3B-4E8A-9C57-2B8D0E5A7F13}
AppName=diskmate
AppVersion={#Version}
AppVerName=diskmate {#Version}
AppPublisher=GIS-Labs
AppPublisherURL=https://github.com/GIS-Labs/diskmate
AppSupportURL=https://github.com/GIS-Labs/diskmate/issues
AppUpdatesURL=https://github.com/GIS-Labs/diskmate/releases
VersionInfoVersion={#NumericVersion}
; Install for all users; {autopf} is C:\Program Files here.
PrivilegesRequired=admin
DefaultDirName={autopf}\diskmate
DefaultGroupName=diskmate
DisableProgramGroupPage=yes
DisableDirPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 10 1809, the same minimum as the program.
MinVersion=10.0.17763
UninstallDisplayIcon={app}\diskmate.exe
UninstallDisplayName=diskmate
OutputBaseFilename=diskmate-v{#Version}-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
; Pick the language from the Windows display language without asking.
ShowLanguageDialog=auto
; Close a running diskmate before replacing or removing its files.
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
; Inno Setup 6 ships no Simplified Chinese; languages/ChineseSimplified.isl is
; the translation from jrsoftware/issrc (tag is-6_7_1,
; Files/Languages/Unofficial/ChineseSimplified.isl).
Name: "chinesesimplified"; MessagesFile: "languages\ChineseSimplified.isl"

[CustomMessages]
english.DeleteUserData=Also delete diskmate's config, logs and operation journal?%n%n%1%n%nChoose No to keep them, for example if you plan to install diskmate again.
chinesesimplified.DeleteUserData=是否同时删除 diskmate 的配置、日志和操作记录？%n%n%1%n%n如果以后还要重新安装 diskmate，可以选“否”保留。

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#BinDir}\diskmate.exe"; DestDir: "{app}"; Flags: ignoreversion
; The elevated helper; diskmate starts it from its own folder.
Source: "{#BinDir}\diskmate-helper.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoDir}\README.zh-CN.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoDir}\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoDir}\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\diskmate"; Filename: "{app}\diskmate.exe"
Name: "{autodesktop}\diskmate"; Filename: "{app}\diskmate.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\diskmate.exe"; Description: "{cm:LaunchProgram,diskmate}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[Code]
// Removes the start-with-Windows value of the user running the uninstaller.
// diskmate keeps its data in %LOCALAPPDATA%\diskmate (see app/src/paths.rs)
// of each user who ran it. Offer to delete the folder of the user running
// the uninstaller (the elevated account); a silent uninstall keeps it.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DataDir: String;
begin
  if CurUninstallStep <> usPostUninstall then
    exit;
  // Starting with Windows (app/src/autostart.rs); off by default.
  RegDeleteValue(HKEY_CURRENT_USER,
    'Software\Microsoft\Windows\CurrentVersion\Run', 'diskmate');
  DataDir := ExpandConstant('{localappdata}\diskmate');
  if not DirExists(DataDir) then
    exit;
  if UninstallSilent then
    exit;
  if MsgBox(FmtMessage(CustomMessage('DeleteUserData'), [DataDir]),
      mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
    DelTree(DataDir, True, True, True);
end;
