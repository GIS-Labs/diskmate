; Inno Setup script for diskmate-v<version>-setup.exe.
;
; Built by .github/workflows/release.yml. To build it locally after
; `cargo build --release -p diskmate`, run from the repository root:
;
;   ISCC.exe /DVersion=0.1.0 /Odist installer\diskmate.iss
;
; /DBinDir=<absolute path> picks another folder for the built exe files.
;
; The installer installs for the current user only and needs no
; administrator rights: the program goes to %LOCALAPPDATA%\Programs\diskmate.

#ifndef Version
  #error Pass the version with /DVersion=X.Y.Z
#endif
; SourcePath is the folder of this script.
#define RepoDir AddBackslash(SourcePath) + ".."
#ifndef BinDir
  #define BinDir RepoDir + "\target\release"
#endif

; Inno Setup ships Simplified Chinese only in some versions; use it when the
; compiler has it, otherwise the installer is English only.
#if FileExists(AddBackslash(CompilerPath) + "Languages\ChineseSimplified.isl")
  #define HaveChinese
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
VersionInfoVersion={#Version}
; Per-user install, no UAC prompt. {autopf} is %LOCALAPPDATA%\Programs here.
PrivilegesRequired=lowest
DefaultDirName={autopf}\diskmate
DefaultGroupName=diskmate
DisableProgramGroupPage=yes
DisableDirPage=auto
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
#ifdef HaveChinese
Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
#endif

[CustomMessages]
english.DeleteUserData=Also delete diskmate's config, logs and operation journal?%n%n%1%n%nChoose No to keep them, for example if you plan to install diskmate again.
#ifdef HaveChinese
chinesesimplified.DeleteUserData=是否同时删除 diskmate 的配置、日志和操作记录？%n%n%1%n%n如果以后还要重新安装 diskmate，可以选“否”保留。
#endif

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#BinDir}\diskmate.exe"; DestDir: "{app}"; Flags: ignoreversion
; The elevated helper from M6. Packaged once the build produces it.
#if FileExists(AddBackslash(BinDir) + "diskmate-helper.exe")
Source: "{#BinDir}\diskmate-helper.exe"; DestDir: "{app}"; Flags: ignoreversion
#endif
Source: "{#RepoDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoDir}\README.zh-CN.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoDir}\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoDir}\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\diskmate"; Filename: "{app}\diskmate.exe"
Name: "{autodesktop}\diskmate"; Filename: "{app}\diskmate.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\diskmate.exe"; Description: "{cm:LaunchProgram,diskmate}"; Flags: nowait postinstall skipifsilent

[Code]
// diskmate keeps its data in %LOCALAPPDATA%\diskmate (see app/src/paths.rs).
// Ask before deleting it; a silent uninstall keeps it.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DataDir: String;
begin
  if CurUninstallStep <> usPostUninstall then
    exit;
  DataDir := ExpandConstant('{localappdata}\diskmate');
  if not DirExists(DataDir) then
    exit;
  if UninstallSilent then
    exit;
  if MsgBox(FmtMessage(CustomMessage('DeleteUserData'), [DataDir]),
      mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
    DelTree(DataDir, True, True, True);
end;
