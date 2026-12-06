; H-files's installer (Inno Setup 6.7.4 or later; 6.6 brought dark mode).
;
;   iscc /DAppVersion=1.0.0 /DArch=x64 /DSourceExe=..\dist\hay-1.0.0.exe /O..\dist installer\hay.iss
;
; `cargo xtask build` runs this when Inno Setup is installed. It installs for the current user by
; default (%LOCALAPPDATA%\Programs\H-files, no administrator approval); the first dialog also offers
; "all users" (Program Files). Besides the files it only writes the uninstall entry Windows lists
; under Settings > Apps.
;
; H-files's own updater runs a newer setup with /VERYSILENT /SUPPRESSMSGBOXES /NORESTART
; /NOREDIRECTIONGUARD, and /LAUNCH to start H-files again when it is done (with /BACKGROUND: in the
; background, no window). Without /LAUNCH (H-files was quit) nothing starts; the next start is the new
; version.
;
; RedirectionGuard (#406): Inno Setup 6.7.0 and later turn on this Windows mitigation for Setup,
; and a process with it can't follow junctions a standard user made (Scoop's `current`: os error
; 448). 6.7.0 to 6.7.3 pass it on to the H-files started by [Run], and so does 6.7.4 when Setup didn't
; have to ask for elevation, as in a per-user install; H-files then starts itself again through the
; desktop shell (crates/app/src/platform/windows/redirection_guard.rs). An update is per-user and
; silent, so the updater turns the mitigation off for it (/NOREDIRECTIONGUARD); an install started
; by hand keeps it.
; Uninstalling runs `hay.exe --uninstall --quiet` first, which undoes what H-files changed itself
; (the search service, "Open folders in H-files", saved passwords, its data folders). Settings are
; kept or removed as asked; /KEEPSETTINGS or /REMOVESETTINGS answer for the in-app "Remove H-files".

; 6.7.0 to 6.7.3 pass RedirectionGuard on to the programs [Run] starts (see above).
#if Ver < EncodeVer(6,7,4)
  #error Inno Setup 6.7.4 or later is needed (6.7.0 to 6.7.3 pass RedirectionGuard on to H-files, #406)
#endif

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef Arch
  #define Arch "x64"
#endif
; Previews only: /DWizardMode=light or dark; releases follow Windows (dynamic).
#ifndef WizardMode
  #define WizardMode "dynamic"
#endif
#ifndef SourceExe
  #error Pass /DSourceExe=&lt;path to hay.exe&gt;
#endif
#if Arch == "arm64"
  #define ArchSuffix "-arm64"
  #define ArchAllowed "arm64"
#else
  #define ArchSuffix ""
  #define ArchAllowed "x64compatible"
#endif

[Setup]
AppId={{E693D2FE-0D3B-4EBA-BF04-B72B42F03461}
AppName=H-files
AppVersion={#AppVersion}
AppVerName=H-files {#AppVersion}
AppPublisher=© Eng. Hayder Fuad — Phone/WhatsApp: +967776797221 — Email: asydalwr@gmail.com
AppCopyright=© Eng. Hayder Fuad — Phone/WhatsApp: +967776797221 — Email: asydalwr@gmail.com
VersionInfoCompany=Eng. Hayder Fuad
VersionInfoCopyright=© Eng. Hayder Fuad — Phone/WhatsApp: +967776797221 — Email: asydalwr@gmail.com
AppContact=Eng. Hayder Fuad — Phone/WhatsApp: +967776797221 — Email: asydalwr@gmail.com
AppPublisherURL=https://github.com/asydalwr/H-files
AppSupportURL=https://github.com/asydalwr/H-files/issues
AppUpdatesURL=https://github.com/asydalwr/H-files/releases
VersionInfoVersion={#Copy(AppVersion, 1, Pos("-", AppVersion + "-") - 1)}
VersionInfoProductName=H-files
VersionInfoDescription=H-files setup
DefaultDirName={autopf}\H-files
DisableProgramGroupPage=yes
DisableReadyPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed={#ArchAllowed}
ArchitecturesInstallIn64BitMode={#ArchAllowed}
MinVersion=10.0.17763
OutputBaseFilename=h-files-{#AppVersion}{#ArchSuffix}-setup
SetupIconFile=..\crates\app\assets\brand\hay.ico
UninstallDisplayIcon={app}\hay.exe
UninstallDisplayName=H-files
WizardStyle=modern {#WizardMode}
WizardSizePercent=100
WizardImageFile=wizard-100.bmp,wizard-125.bmp,wizard-150.bmp,wizard-175.bmp,wizard-200.bmp
WizardSmallImageFile=wizard-small-100.bmp,wizard-small-125.bmp,wizard-small-150.bmp,wizard-small-175.bmp,wizard-small-200.bmp
; Dynamic mode takes separate images for dark; the transparent ones work on both backgrounds.
WizardImageFileDynamicDark=wizard-100.bmp,wizard-125.bmp,wizard-150.bmp,wizard-175.bmp,wizard-200.bmp
WizardSmallImageFileDynamicDark=wizard-small-100.bmp,wizard-small-125.bmp,wizard-small-150.bmp,wizard-small-175.bmp,wizard-small-200.bmp
WizardImageAlphaFormat=defined
WizardImageStretch=no
WizardImageBackColor=$fbfbfb
WizardImageBackColorDynamicDark=$272727
Compression=lzma2/max
SolidCompression=yes
; H-files is asked to quit first (PrepareToInstall); whatever is left is closed by Windows.
CloseApplications=force
CloseApplicationsFilter=hay.exe
RestartApplications=no

; Traditional and Simplified Chinese when this Inno Setup has them (they ship as unofficial
; translations in some versions).
#define ZhTw FileExists(CompilerPath + "Languages\ChineseTraditional.isl")
#define ZhCn FileExists(CompilerPath + "Languages\ChineseSimplified.isl")
#define Ar FileExists(CompilerPath + "Languages\Arabic.isl")

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
#if ZhTw
Name: "zhtw"; MessagesFile: "compiler:Languages\ChineseTraditional.isl"
#endif
#if ZhCn
Name: "zhcn"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
#endif
#if Ar
Name: "ar"; MessagesFile: "compiler:Languages\Arabic.isl"
#endif

[Messages]
; The tasks page starts the install (no Ready page), and its button says so.
en.SelectTasksLabel2=Select the additional tasks you would like Setup to perform while installing [name], then click Install.
#if Ar
ar.SelectTasksLabel2=اختر المهام الإضافية التي تريد من المثبّت تنفيذها أثناء تثبيت [name]، ثم انقر على تثبيت.
#endif

[CustomMessages]
en.KeepSettings=Keep your H-files settings, pinned folders and workspaces for next time?
#if ZhTw
zhtw.KeepSettings=要保留 H-files 的設定、釘選的資料夾和工作區，下次安裝時繼續使用嗎？
#endif
#if ZhCn
zhcn.KeepSettings=要保留 H-files 的设置、固定的文件夹和工作区，下次安装时继续使用吗？
#endif
#if Ar
ar.KeepSettings=هل تريد الاحتفاظ بإعدادات H-files والمجلدات المثبّتة ومساحات العمل للاستخدام لاحقاً؟
#endif

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "hay.exe"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"
Source: "..\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"
Source: "..\THIRD_PARTY_LICENSES.md"; DestDir: "{app}"

[Icons]
; The installed copy's AppUserModelID (`crates/platform/src/windows/app_id.rs`): pinned from
; these, H-files shares the taskbar button of its windows (#589).
Name: "{autoprograms}\H-files"; Filename: "{app}\hay.exe"; AppUserModelID: "Asydalwr.H-files"
Name: "{autodesktop}\H-files"; Filename: "{app}\hay.exe"; AppUserModelID: "Asydalwr.H-files"; Tasks: desktopicon

[Run]
Filename: "{app}\hay.exe"; Description: "{cm:LaunchProgram,H-files}"; Flags: nowait postinstall skipifsilent runasoriginaluser
; After an update H-files reopens the tabs that were open (`--after-update`; 0: the old process is
; already gone, there is nothing to wait for).
Filename: "{app}\hay.exe"; Parameters: "--after-update 0"; Check: LaunchAfterUpdate; Flags: nowait runasoriginaluser
; Updated while H-files ran in the background with no window open: back in the background.
Filename: "{app}\hay.exe"; Parameters: "--background"; Check: LaunchInBackground; Flags: nowait runasoriginaluser

[Code]
var
  KeepSettings: Boolean;

function HasParam(Name: String): Boolean;
begin
  Result := Pos(Uppercase(Name), Uppercase(GetCmdTail)) > 0;
end;

{ H-files's updater passes /LAUNCH so the new version starts when the silent update is done. }
function LaunchAfterUpdate: Boolean;
begin
  Result := WizardSilent and HasParam('/LAUNCH') and not HasParam('/BACKGROUND');
end;

{ /LAUNCH /BACKGROUND: H-files ran in the background with no window, and goes back to that. }
function LaunchInBackground: Boolean;
begin
  Result := WizardSilent and HasParam('/LAUNCH') and HasParam('/BACKGROUND');
end;

{ Without the Ready page, the page before it starts the install: say so on its button. }
procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = wpSelectTasks then
    WizardForm.NextButton.Caption := SetupMessage(msgButtonInstall);
end;

{ Ask a running H-files to quit before its exe is replaced. Nothing happens when none is running. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  Result := '';
  if FileExists(ExpandConstant('{app}\hay.exe')) then
  begin
    { Returns once H-files is gone (up to 10 s); whatever is left is closed by Windows. }
    Exec(ExpandConstant('{app}\hay.exe'), '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Params: String;
  Code, I: Integer;
begin
  if CurUninstallStep = usUninstall then
  begin
    if HasParam('/KEEPSETTINGS') then
      KeepSettings := True
    else if HasParam('/REMOVESETTINGS') then
      KeepSettings := False
    else if UninstallSilent then
      KeepSettings := True
    else
      KeepSettings := MsgBox(CustomMessage('KeepSettings'), mbConfirmation, MB_YESNO) = IDYES;
    Params := '--uninstall --quiet';
    if KeepSettings then
      Params := Params + ' --keep-settings';
    Exec(ExpandConstant('{app}\hay.exe'), Params, '', SW_HIDE, ewWaitUntilTerminated, Code);
    { H-files has quit, but Windows may hold its exe a moment longer: wait until it can go. }
    for I := 1 to 30 do
    begin
      if not FileExists(ExpandConstant('{app}\hay.exe')) then
        Break;
      if DeleteFile(ExpandConstant('{app}\hay.exe')) then
        Break;
      Sleep(500);
    end;
  end;
end;
