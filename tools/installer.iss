[Setup]
AppId=Hat0uma.Vima
AppName=Vima
AppVersion={#Version}
AppPublisher=hat0uma
AppPublisherURL=https://github.com/hat0uma/vima
DefaultDirName={localappdata}\Programs\Vima
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\explorer\Vima.ico
SetupIconFile={#Payload}\explorer\Vima.ico
OutputBaseFilename=vima-win64-setup
Compression=lzma2/fast
SolidCompression=yes
WizardStyle=modern
RestartApplications=no
CloseApplications=no

[Languages]
Name: "japanese"; MessagesFile: "compiler:Languages\Japanese.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
japanese.Menu=エクスプローラーに「Vima で開く」を追加する
english.Menu=Add Vima to the File Explorer context menu
japanese.MenuError=右クリックメニューを変更できませんでした。インストール先の context-menu.ps1 を確認してください。
english.MenuError=Could not update the Explorer menu. Check context-menu.ps1 in the installation directory.

[Tasks]
Name: "menu"; Description: "{cm:Menu}"

[Files]
Source: "{#Payload}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{userprograms}\Vima"; Filename: "{app}\bin\vima.exe"; WorkingDir: "{%USERPROFILE}"; IconFilename: "{app}\explorer\Vima.ico"

[Code]
procedure UpdateMenu(Remove: Boolean);
var
  Args: String;
  ResultCode: Integer;
begin
  Args := '-NoProfile -NonInteractive -ExecutionPolicy Bypass -File "' +
          ExpandConstant('{app}\context-menu.ps1') + '"';
  if Remove then Args := Args + ' -Remove';
  if not Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
              Args, '', SW_HIDE, ewWaitUntilTerminated, ResultCode) or (ResultCode <> 0) then
    SuppressibleMsgBox(CustomMessage('MenuError'), mbError, MB_OK, IDOK);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then UpdateMenu(not WizardIsTaskSelected('menu'));
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then UpdateMenu(True);
end;
