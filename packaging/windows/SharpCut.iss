; Inno Setup 6. Build the portable zip first, unpack it, then:
;   iscc /DSourceDir=<unpacked SharpCut folder> /DVCRedist=<vc_redist.x64.exe> [/DArch=arm64] packaging\windows\SharpCut.iss
#ifndef Arch
  #define Arch "x64"
#endif
#ifndef SourceDir
  #error Pass /DSourceDir=<unpacked portable folder>
#endif
#ifndef VCRedist
  #error Pass /DVCRedist=<Microsoft's vc_redist of the same architecture>
#endif
#define Allowed Arch == "arm64" ? "arm64" : "x64compatible"
#define VCSetup "vc_redist." + Arch + ".exe"
#define VCVersion GetVersionNumbersString(VCRedist)
#define AppName "SharpCut"
#ifndef AppVersion
  #define AppVersion "2.1.1"
#endif
#define AppExe "SharpCut.exe"
#define AppURL "https://github.com/philipbutkiewicz/SharpCut"

[Setup]
; Same as v1, so v2 upgrades it in place.
AppId={{FF3E4F19-E9F9-4326-A1B6-96385A7E4F23}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher=Conflagrate
AppCopyright=Copyright © 2021-2026 Conflagrate
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}
AppUpdatesURL={#AppURL}/releases
VersionInfoVersion={#AppVersion}
DefaultDirName={autopf}\{#AppName}
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\{#AppExe}
ArchitecturesAllowed={#Allowed}
ArchitecturesInstallIn64BitMode={#Allowed}
ChangesAssociations=yes
PrivilegesRequiredOverridesAllowed=dialog
OutputBaseFilename=SharpCut-{#AppVersion}-windows-{#Arch}-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "polish"; MessagesFile: "compiler:Languages\Polish.isl"
Name: "japanese"; MessagesFile: "compiler:Languages\Japanese.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceDir}\*"; Excludes: "\RUNTIME.txt"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#VCRedist}"; DestName: "{#VCSetup}"; Flags: dontcopy

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

[Registry]
; .sharpcut opens in SharpCut; video types only offer it under "Open with".
Root: HKA; Subkey: "Software\Classes\.sharpcut"; ValueType: string; ValueData: "SharpCut.Project"; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKA; Subkey: "Software\Classes\SharpCut.Project"; ValueType: string; ValueData: "SharpCut Project"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\SharpCut.Project\DefaultIcon"; ValueType: string; ValueData: "{app}\{#AppExe},0"
Root: HKA; Subkey: "Software\Classes\SharpCut.Project\shell\open\command"; ValueType: string; ValueData: """{app}\{#AppExe}"" ""%1"""
Root: HKA; Subkey: "Software\Classes\Applications\{#AppExe}"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Applications\{#AppExe}\shell\open\command"; ValueType: string; ValueData: """{app}\{#AppExe}"" ""%1"""
Root: HKA; Subkey: "Software\Classes\Applications\{#AppExe}\SupportedTypes"; ValueType: string; ValueName: ".mp4"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#AppExe}\SupportedTypes"; ValueType: string; ValueName: ".m4v"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#AppExe}\SupportedTypes"; ValueType: string; ValueName: ".mov"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#AppExe}\SupportedTypes"; ValueType: string; ValueName: ".mkv"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#AppExe}\SupportedTypes"; ValueType: string; ValueName: ".webm"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#AppExe}\SupportedTypes"; ValueType: string; ValueName: ".avi"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#AppExe}\SupportedTypes"; ValueType: string; ValueName: ".ts"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#AppExe}\SupportedTypes"; ValueType: string; ValueName: ".mts"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#AppExe}\SupportedTypes"; ValueType: string; ValueName: ".m2ts"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#AppExe}\SupportedTypes"; ValueType: string; ValueName: ".mpg"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#AppExe}\SupportedTypes"; ValueType: string; ValueName: ".mpeg"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#AppExe}\SupportedTypes"; ValueType: string; ValueName: ".flv"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#AppExe}\SupportedTypes"; ValueType: string; ValueName: ".wmv"; ValueData: ""

[CustomMessages]
english.RuntimeFailed=The Microsoft Visual C++ runtime could not be installed (code %1). Install it from https://aka.ms/vc14/{#VCSetup} and run this setup again.
polish.RuntimeFailed=Nie udało się zainstalować środowiska Microsoft Visual C++ (kod %1). Zainstaluj je z https://aka.ms/vc14/{#VCSetup} i uruchom instalator ponownie.
japanese.RuntimeFailed=Microsoft Visual C++ ランタイムをインストールできませんでした (コード %1)。https://aka.ms/vc14/{#VCSetup} からインストールして、セットアップをもう一度実行してください。

[Code]
var
  Restart: Boolean;

function RuntimePresent: Boolean;
var
  Key, Version: String;
  Installed: Cardinal;
  Found, Needed: Int64;
begin
  Key := 'SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\{#Arch}';
  Result := RegQueryDWordValue(HKLM64, Key, 'Installed', Installed) and (Installed = 1)
    and RegQueryStringValue(HKLM64, Key, 'Version', Version)
    and StrToVersion(Copy(Version, 2, Length(Version)), Found)
    and StrToVersion('{#VCVersion}', Needed)
    and (ComparePackedVersion(Found, Needed) >= 0);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Mode: String;
  Code: Integer;
begin
  Result := '';
  if RuntimePresent then
  begin
    Log('Visual C++ runtime present');
    exit;
  end;
  ExtractTemporaryFile('{#VCSetup}');
  if WizardSilent then Mode := '/quiet' else Mode := '/passive';
  // It asks for administrator rights itself, also in a per-user install.
  Exec(ExpandConstant('{tmp}\{#VCSetup}'), '/install /norestart ' + Mode, '', SW_SHOW,
    ewWaitUntilTerminated, Code);
  Log('Visual C++ runtime setup returned ' + IntToStr(Code));
  // 1638: a newer one is there already.
  Restart := Code = 3010;
  if (Code <> 0) and (Code <> 1638) and not Restart then
    Result := FmtMessage(CustomMessage('RuntimeFailed'), [IntToStr(Code)]);
end;

function NeedRestart: Boolean;
begin
  Result := Restart;
end;
