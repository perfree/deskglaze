; DeskGlaze Windows 安装脚本（Inno Setup 6.3+，单安装包同时支持 x64 与 ARM64）
; 仅当前用户安装，不需要管理员权限；默认安装目录 %LOCALAPPDATA%\Programs\DeskGlaze
;
; 编译示例：
;   iscc.exe /DAppVersion=0.2.5 /DAppTag=v0.2.5 /DX64Dir=stage\x64\DeskGlaze /DArm64Dir=stage\arm64\DeskGlaze /Oout dist\installer.iss

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef AppTag
  #define AppTag "v" + AppVersion
#endif
#ifndef X64Dir
  #define X64Dir "..\target\release"
#endif
#ifndef Arm64Dir
  #define Arm64Dir X64Dir
#endif

[Setup]
; 与 src/install.rs 的约定保持一致：HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\DeskGlaze_is1
AppId=DeskGlaze
AppName=DeskGlaze
AppVersion={#AppVersion}
AppVerName=DeskGlaze {#AppVersion}
AppPublisher=perfree
AppPublisherURL=https://github.com/perfree/deskglaze
AppSupportURL=https://github.com/perfree/deskglaze/issues
AppUpdatesURL=https://github.com/perfree/deskglaze/releases
; UninstallDisplayName 固定为 DeskGlaze，版本由 DisplayVersion 承载（在线更新后由主程序同步）
UninstallDisplayName=DeskGlaze
UninstallDisplayIcon={app}\deskglaze.exe
SetupIconFile=..\assets\deskglaze.ico
VersionInfoVersion={#AppVersion}.0
VersionInfoProductName=DeskGlaze
VersionInfoProductVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\DeskGlaze
DefaultGroupName=DeskGlaze
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=
ArchitecturesAllowed=x64compatible or arm64
ArchitecturesInstallIn64BitMode=x64compatible or arm64
MinVersion=10.0
; 由主程序 --restore / --uninstall 负责平滑退出并还原任务栏，不走 Restart Manager 强关
CloseApplications=no
RestartApplications=no
OutputBaseFilename=DeskGlaze-{#AppTag}-setup
Compression=lzma2/max
SolidCompression=yes
ShowLanguageDialog=no
LanguageDetectionMethod=uilanguage
#if VER >= 0x06060000
WizardStyle=modern dynamic
#else
WizardStyle=modern
#endif

[Languages]
Name: "chinesesimplified"; MessagesFile: "ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
chinesesimplified.RestoreTaskbar=恢复系统任务栏
english.RestoreTaskbar=Restore Windows Taskbar
chinesesimplified.WindowEffects=窗口控制与神奇效果
english.WindowEffects=Window controls and the Genie effect
chinesesimplified.EnableAdminHelper=安装完成后启动 DeskGlaze 时启用管理员助手，支持任务管理器等管理员窗口（需 Windows 确认）
english.EnableAdminHelper=Enable Admin Helper for elevated apps like Task Manager when launching DeskGlaze after setup (requires Windows approval)
chinesesimplified.UninstallDataTitle=卸载 DeskGlaze
english.UninstallDataTitle=Uninstall DeskGlaze
chinesesimplified.UninstallDataHint=配置和插件保存在 %APPDATA%\DeskGlaze，默认保留，重新安装后可继续使用。
english.UninstallDataHint=Settings and plugins are stored in %APPDATA%\DeskGlaze and kept by default so you can reuse them if you reinstall.
chinesesimplified.UninstallDataCheck=同时删除配置、插件和日志（%APPDATA%\DeskGlaze）
english.UninstallDataCheck=Also remove settings, plugins, and logs (%APPDATA%\DeskGlaze)
chinesesimplified.UninstallContinue=继续卸载
english.UninstallContinue=Continue
chinesesimplified.UninstallPartialIntro=卸载已完成，但以下清理步骤未能全部完成：
english.UninstallPartialIntro=Uninstall finished, but some cleanup steps did not complete:
chinesesimplified.UninstallPartialProc=- 仍有运行中的 DeskGlaze 进程未能退出，请手动退出后检查安装目录。
english.UninstallPartialProc=- DeskGlaze could not fully exit; please close it manually and check the install folder.
chinesesimplified.UninstallPartialAutostart=- 开机自启动项未能移除，可在「任务计划程序」或「任务管理器 → 启动应用」中手动关闭。
english.UninstallPartialAutostart=- Autostart entry could not be removed; please disable it in Task Scheduler or Task Manager.
chinesesimplified.UninstallPartialAdmin=- 管理员助手未被卸载（可能取消了 UAC 确认），相关文件位于 Program Files\DeskGlaze，计划任务名为 DeskGlaze Admin Helper。
english.UninstallPartialAdmin=- Admin Helper was not removed (UAC may have been cancelled); its files are in Program Files\DeskGlaze and its task is named DeskGlaze Admin Helper.
chinesesimplified.UninstallExecFailed=- 未能启动卸载清理程序，请手动检查任务栏、自启动项与管理员助手状态。
english.UninstallExecFailed=- Could not run the uninstall helper; please check your taskbar, autostart entry, and Admin Helper manually.
chinesesimplified.UninstallDataDeleteFailed=- 部分配置、插件或日志文件因被占用未能删除，请手动清理 %APPDATA%\DeskGlaze。
english.UninstallDataDeleteFailed=- Some settings, plugins, or logs could not be removed (files may be in use); please delete %APPDATA%\DeskGlaze manually.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "adminhelper"; Description: "{cm:EnableAdminHelper}"; GroupDescription: "{cm:WindowEffects}"; Flags: unchecked checkedonce

[Files]
; 供安装/覆盖前平滑关闭运行中的旧版或便携版（与下方正式安装文件共享压缩数据，不增加安装包体积）
Source: "{#Arm64Dir}\deskglaze.exe"; DestName: "deskglaze-arm64.exe"; Flags: dontcopy
Source: "{#X64Dir}\deskglaze.exe"; DestName: "deskglaze-x64.exe"; Flags: dontcopy solidbreak
; 按目标系统架构安装原生二进制（ARM64 优先，其余 x64）
Source: "{#Arm64Dir}\deskglaze.exe"; DestDir: "{app}"; DestName: "deskglaze.exe"; Check: PreferArm64Files; Flags: ignoreversion solidbreak
Source: "{#X64Dir}\deskglaze.exe"; DestDir: "{app}"; DestName: "deskglaze.exe"; Check: PreferX64Files; Flags: ignoreversion solidbreak
; 公共文件
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion solidbreak
Source: "恢复系统任务栏.cmd"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\DeskGlaze\DeskGlaze"; Filename: "{app}\deskglaze.exe"
Name: "{autoprograms}\DeskGlaze\{cm:RestoreTaskbar}"; Filename: "{app}\deskglaze.exe"; Parameters: "--restore"
Name: "{autoprograms}\DeskGlaze\{cm:UninstallProgram,DeskGlaze}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\DeskGlaze"; Filename: "{app}\deskglaze.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\deskglaze.exe"; Parameters: "{code:LaunchParameters}"; Description: "{cm:LaunchProgram,DeskGlaze}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; 兜底清理在线更新可能残留的临时副本与空安装目录
Type: files; Name: "{app}\*.update-old.exe"
Type: files; Name: "{app}\*.update-new.exe"
Type: dirifempty; Name: "{app}"

[Code]
var
  RemoveUserData: Boolean;
  DataDeleteFailed: Boolean;
  UninstallExecOk: Boolean;
  UninstallExitCode: Integer;

function LaunchParameters(Param: String): String;
begin
  Result := '';
  if WizardIsTaskSelected('adminhelper') then
    Result := '--enable-admin';
end;

function PreferArm64Files: Boolean;
begin
  Result := IsArm64;
end;

function PreferX64Files: Boolean;
begin
  Result := not PreferArm64Files and IsX64Compatible;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  TmpName, TmpExe: String;
  ResultCode: Integer;
begin
  Result := '';
  // 从便携版或旧版切换安装时，只运行安装包自带的可信新版程序平滑退出并还原任务栏
  if (FindWindowByClassName('DeskGlazeCtl') <> 0) or
     (FindWindowByClassName('PerfreeDockCtl') <> 0) then
  begin
    if PreferArm64Files then
      TmpName := 'deskglaze-arm64.exe'
    else
      TmpName := 'deskglaze-x64.exe';
    ExtractTemporaryFile(TmpName);
    TmpExe := ExpandConstant('{tmp}\' + TmpName);
    Exec(TmpExe, '--restore', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  end;
end;

function AskRemoveUserData: Boolean;
var
  Form: TSetupForm;
  HintLabel: TNewStaticText;
  CheckBox: TNewCheckBox;
  OkBtn: TNewButton;
  BtnWidth: Integer;
begin
  Result := False;
#if VER >= 0x06060000
  Form := CreateCustomForm(430, 152, False, True);
#else
  Form := CreateCustomForm();
  Form.ClientWidth := ScaleX(430);
  Form.ClientHeight := ScaleY(152);
#endif
  try
    Form.Caption := CustomMessage('UninstallDataTitle');

    HintLabel := TNewStaticText.Create(Form);
    HintLabel.Parent := Form;
    HintLabel.Left := ScaleX(16);
    HintLabel.Top := ScaleY(14);
    HintLabel.Width := Form.ClientWidth - ScaleX(32);
    HintLabel.Height := ScaleY(42);
    HintLabel.AutoSize := False;
    HintLabel.WordWrap := True;
    HintLabel.Caption := CustomMessage('UninstallDataHint');

    CheckBox := TNewCheckBox.Create(Form);
    CheckBox.Parent := Form;
    CheckBox.Left := ScaleX(16);
    CheckBox.Top := ScaleY(64);
    CheckBox.Width := Form.ClientWidth - ScaleX(32);
    CheckBox.Height := ScaleY(24);
    CheckBox.Checked := False;
    CheckBox.Caption := CustomMessage('UninstallDataCheck');

    OkBtn := TNewButton.Create(Form);
    OkBtn.Parent := Form;
    OkBtn.Caption := CustomMessage('UninstallContinue');
    BtnWidth := Form.CalculateButtonWidth([OkBtn.Caption]);
    if BtnWidth < ScaleX(88) then
      BtnWidth := ScaleX(88);
    OkBtn.Width := BtnWidth;
    OkBtn.Height := ScaleY(26);
    OkBtn.Left := Form.ClientWidth - BtnWidth - ScaleX(16);
    OkBtn.Top := Form.ClientHeight - ScaleY(38);
    OkBtn.ModalResult := mrOk;
    OkBtn.Default := True;

    Form.ActiveControl := OkBtn;
    if Form.ShowModal() = mrOk then
      Result := CheckBox.Checked;
  finally
    Form.Free();
  end;
end;

procedure ShowUninstallWarning;
var
  Msg: String;
begin
  Msg := CustomMessage('UninstallPartialIntro');
  if not UninstallExecOk then
    Msg := Msg + #13#10 + CustomMessage('UninstallExecFailed')
  else begin
    if (UninstallExitCode and 1) <> 0 then
      Msg := Msg + #13#10 + CustomMessage('UninstallPartialProc');
    if (UninstallExitCode and 2) <> 0 then
      Msg := Msg + #13#10 + CustomMessage('UninstallPartialAutostart');
    if (UninstallExitCode and 4) <> 0 then
      Msg := Msg + #13#10 + CustomMessage('UninstallPartialAdmin');
  end;
  if DataDeleteFailed then
    Msg := Msg + #13#10 + CustomMessage('UninstallDataDeleteFailed');
  MsgBox(Msg, mbInformation, MB_OK);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  AppExe, DataDir: String;
begin
  case CurUninstallStep of
    usUninstall:
      begin
        RemoveUserData := False;
        DataDeleteFailed := False;
        UninstallExecOk := False;
        UninstallExitCode := 0;
        DataDir := ExpandConstant('{userappdata}\DeskGlaze');
        if (not UninstallSilent) and DirExists(DataDir) then
          RemoveUserData := AskRemoveUserData();
        AppExe := ExpandConstant('{app}\deskglaze.exe');
        if FileExists(AppExe) then
          UninstallExecOk := Exec(AppExe, '--uninstall', '', SW_HIDE, ewWaitUntilTerminated, UninstallExitCode);
      end;
    usPostUninstall:
      begin
        DataDir := ExpandConstant('{userappdata}\DeskGlaze');
        if RemoveUserData and DirExists(DataDir) then
        begin
          if (not DelTree(DataDir, True, True, True)) and DirExists(DataDir) then
            DataDeleteFailed := True;
        end;
        if (not UninstallSilent) and ((not UninstallExecOk) or (UninstallExitCode <> 0) or DataDeleteFailed) then
          ShowUninstallWarning();
      end;
  end;
end;
