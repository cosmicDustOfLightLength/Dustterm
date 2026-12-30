; Windows installer as an .exe file (Inno Setup 6). Built by package.ps1. The AppId must never change.
; It installs for one user, so it needs no administrator.
#ifndef Version
  #error Give the version: /DVersion=1.2.3
#endif

[Setup]
AppId={{C1A7D4B2-6F0E-4E8B-9B57-3D2E8A61F0C4}
AppName=Dustterm
AppVersion={#Version}
AppVerName=Dustterm {#Version}
AppPublisher=cosmicDustOfLightLength
AppPublisherURL=https://github.com/cosmicDustOfLightLength/Dustterm
VersionInfoVersion={#Version}
DefaultDirName={localappdata}\Programs\Dustterm
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
DisableProgramGroupPage=yes
WizardStyle=modern
SetupIconFile={#Root}\resources\icons\icon.ico
UninstallDisplayIcon={app}\dustterm.exe
Compression=lzma2/max
SolidCompression=yes
OutputDir={#Output}
OutputBaseFilename=Dustterm-{#Version}-x64-setup

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "pl"; MessagesFile: "compiler:Languages\Polish.isl"

[CustomMessages]
en.RemoveOld=Dustterm was installed on this computer with the .msi file. That copy will be removed first; Windows may ask for the administrator's permission once.%n%nYour hosts, passwords and settings stay.
pl.RemoveOld=Dustterm był już zainstalowany z pliku .msi. Tamta kopia zostanie najpierw usunięta; Windows może raz zapytać o zgodę administratora.%n%nTwoje hosty, hasła i ustawienia zostają.
en.OldStays=The older copy of Dustterm was not removed, so nothing was installed. Close Dustterm and try again, or uninstall it in Settings > Apps.
pl.OldStays=Starsza kopia Dustterma nie została usunięta, więc nic nie zainstalowano. Zamknij Dustterm i spróbuj ponownie albo odinstaluj go w Ustawienia > Aplikacje.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "{#Files}\*"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Dustterm"; Filename: "{app}\dustterm.exe"
Name: "{autodesktop}\Dustterm"; Filename: "{app}\dustterm.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\dustterm.exe"; Description: "{cm:LaunchProgram,Dustterm}"; Flags: nowait postinstall skipifsilent

[Code]
const
  { The UpgradeCode of dustterm.wxs. }
  MsiFamily = '{6E0B5B1C-9A43-4C0E-8B0F-6C1B7D2F54A1}';

function MsiEnumRelatedProducts(Family: String; Reserved, Index: DWORD; Product: String): UINT;
  external 'MsiEnumRelatedProductsW@msi.dll stdcall';

function MsiProduct(Index: DWORD; var Product: String): Boolean;
begin
  { A product code has 38 characters. }
  Product := StringOfChar(#0, 39);
  Result := MsiEnumRelatedProducts(MsiFamily, 0, Index, Product) = 0;
  if Result then
    SetLength(Product, 38);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Product: String;
  Code: Integer;
begin
  Result := '';
  if not MsiProduct(0, Product) then
    Exit;
  if SuppressibleMsgBox(CustomMessage('RemoveOld'), mbInformation, MB_OKCANCEL, IDOK) = IDOK then
    while MsiProduct(0, Product) do
      { 3010: removed, but Windows wants to restart later. }
      if not Exec(ExpandConstant('{sys}\msiexec.exe'), '/x ' + Product + ' /passive /norestart', '',
        SW_SHOW, ewWaitUntilTerminated, Code) or ((Code <> 0) and (Code <> 3010)) then
        Break;
  if MsiProduct(0, Product) then
    Result := CustomMessage('OldStays');
end;
