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
ChangesEnvironment=yes
ChangesAssociations=yes

[Languages]
Name: "japanese"; MessagesFile: "compiler:Languages\Japanese.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
japanese.Menu=エクスプローラーに「Vima で開く」を追加する
english.Menu=Add Vima to the File Explorer context menu
japanese.MenuError=右クリックメニューを変更できませんでした。インストール先の context-menu.ps1 を確認してください。
english.MenuError=Could not update the Explorer menu. Check context-menu.ps1 in the installation directory.
japanese.AddPath=ユーザーの PATH に Vima の bin フォルダーを追加する
english.AddPath=Add Vima's bin directory to the user PATH
japanese.PathError=ユーザーの PATH を変更できませんでした。
english.PathError=Could not update the user PATH.
japanese.AssociateWithFiles=サポートされているファイルの種類のエディターとして Vima を登録する
english.AssociateWithFiles=Register Vima as an editor for supported file types

[Tasks]
Name: "menu"; Description: "{cm:Menu}"
Name: "addpath"; Description: "{cm:AddPath}"
Name: "associatewithfiles"; Description: "{cm:AssociateWithFiles}"

[Files]
Source: "{#Payload}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "installer-path.ps1"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\Vima"; Filename: "{app}\bin\vima.exe"; WorkingDir: "{%USERPROFILE}"; IconFilename: "{app}\explorer\Vima.ico"

[Registry]
; Offer Vima as a handler without setting the default value of any extension.
#define AppKey "Software\Classes\Applications\vima.exe"
#define ProgKey "Software\Classes\Vima.Text"
#define OpenCommand '""{app}\bin\vima.exe"" -- ""%1""'
Root: HKCU; Subkey: "{#AppKey}"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "Vima"; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKCU; Subkey: "{#AppKey}\DefaultIcon"; ValueType: string; ValueData: """{app}\explorer\Vima.ico"",0"; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKCU; Subkey: "{#AppKey}\shell"; Flags: uninsdeletekeyifempty
Root: HKCU; Subkey: "{#AppKey}\shell\open"; Flags: uninsdeletekeyifempty
Root: HKCU; Subkey: "{#AppKey}\shell\open\command"; ValueType: string; ValueData: "{#OpenCommand}"; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKCU; Subkey: "{#ProgKey}"; ValueType: string; ValueData: "Vima Text Document"; Flags: uninsdeletekey; Tasks: associatewithfiles
Root: HKCU; Subkey: "{#ProgKey}\DefaultIcon"; ValueType: string; ValueData: """{app}\explorer\Vima.ico"",0"; Tasks: associatewithfiles
Root: HKCU; Subkey: "{#ProgKey}\shell\open\command"; ValueType: string; ValueData: "{#OpenCommand}"; Tasks: associatewithfiles

; Exclude executable script extensions (.bat, .cmd) so double-click execution stays intact;
; edit those via the "*" Explorer context menu instead.
#define Types "txt md markdown rst log csv tsv json jsonc yaml yml toml xml ini cfg conf env lua vim rs c h cpp hpp cs go java py rb php js jsx ts tsx html css scss sql sh ps1"
#sub RegisterType
  #define Ext "." + Copy(Types, 1, Pos(" ", Types) - 1)
  Root: HKCU; Subkey: "{#AppKey}\SupportedTypes"; ValueType: string; ValueName: "{#Ext}"; ValueData: ""; Flags: uninsdeletevalue uninsdeletekeyifempty; Tasks: associatewithfiles
  Root: HKCU; Subkey: "Software\Classes\{#Ext}"; Flags: uninsdeletekeyifempty; Tasks: associatewithfiles
  Root: HKCU; Subkey: "Software\Classes\{#Ext}\OpenWithProgids"; ValueType: string; ValueName: "Vima.Text"; ValueData: ""; Flags: uninsdeletevalue uninsdeletekeyifempty; Tasks: associatewithfiles
#endsub
#for {Types = Types + " "; Len(Types) > 0; Types = Copy(Types, Pos(" ", Types) + 1)} RegisterType

[Code]
procedure RunScript(ScriptName, ErrorMessage: String; Remove: Boolean);
var
  Args: String;
  ResultCode: Integer;
begin
  Args := '-NoProfile -NonInteractive -ExecutionPolicy Bypass -File "' +
          ExpandConstant('{app}\') + ScriptName + '"';
  if Remove then Args := Args + ' -Remove';
  if not Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
              Args, '', SW_HIDE, ewWaitUntilTerminated, ResultCode) or (ResultCode <> 0) then
    SuppressibleMsgBox(CustomMessage(ErrorMessage), mbError, MB_OK, IDOK);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then begin
    RunScript('context-menu.ps1', 'MenuError', not WizardIsTaskSelected('menu'));
    RunScript('installer-path.ps1', 'PathError', not WizardIsTaskSelected('addpath'));
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then begin
    RunScript('context-menu.ps1', 'MenuError', True);
    RunScript('installer-path.ps1', 'PathError', True);
  end;
end;
