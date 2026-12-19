# Silent per-user install, export from the installed app without FFmpeg on PATH, association check,
# silent uninstall and a check that nothing is left.
param([string]$Setup, [string]$Folder, [string]$TestVideo)
$ErrorActionPreference = 'Stop'
$id = '{FF3E4F19-E9F9-4326-A1B6-96385A7E4F23}_is1'
$classes = 'Software\Classes'
$keys = foreach ($hive in 'HKCU:', 'HKLM:') {
    "$hive\$classes\.sharpcut", "$hive\$classes\SharpCut.Project", "$hive\$classes\Applications\SharpCut.exe",
    "$hive\Software\Microsoft\Windows\CurrentVersion\Uninstall\$id"
}
$keys += "HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\$id"
$links = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\SharpCut.lnk", "$([Environment]::GetFolderPath('Desktop'))\SharpCut.lnk"
# The AppId is the one of SharpCut v1: never touch an existing installation.
$existing = @($keys) + $links | Where-Object { Test-Path $_ }
if ($existing) { throw "already present, not testing the installer: $existing" }

$installed = $false
try {
    $run = Start-Process $Setup -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/CURRENTUSER', "/DIR=`"$Folder`"", "/LOG=`"$Folder-setup.log`"" -Wait -PassThru
    if ($run.ExitCode -ne 0) { throw "setup failed: $($run.ExitCode)" }
    $installed = $true
    "installed $((Get-ChildItem -Recurse -File $Folder).Count) files"
    Select-String -Path "$Folder-setup.log" -Pattern 'Visual C\+\+' | ForEach-Object Line

    $out = "$Folder-out"
    $run = Start-Process "$Folder\SharpCut.exe" -ArgumentList '--export-smoke', "`"$out`"", "`"$TestVideo`"" -Wait -PassThru -NoNewWindow `
        -RedirectStandardOutput "$Folder-stdout.txt" -RedirectStandardError "$Folder-stderr.txt"
    Get-Content "$Folder-stdout.txt", "$Folder-stderr.txt"
    if ($run.ExitCode -ne 0) { throw "export from the installed app failed: $($run.ExitCode)" }

    function value($key) { (Get-Item -LiteralPath $key).GetValue('') }
    $user = "HKCU:\$classes"
    $command = "`"$Folder\SharpCut.exe`" `"%1`""
    if ((value "$user\.sharpcut") -ne 'SharpCut.Project') { throw '.sharpcut is not associated' }
    if ((value "$user\SharpCut.Project\shell\open\command") -ne $command) { throw 'wrong open command for projects' }
    if ((value "$user\Applications\SharpCut.exe\shell\open\command") -ne $command) { throw 'wrong Open with command' }
    $types = (Get-Item "$user\Applications\SharpCut.exe\SupportedTypes").Property
    "associations ok: .sharpcut; Open with for $($types -join ' ')"
    foreach ($type in $types) {
        if (Test-Path "$user\$type") {
            if ((value "$user\$type") -like 'SharpCut*') { throw "$type default was taken over" }
        }
    }
    if (-not (Test-Path $links[0])) { throw 'no Start menu shortcut' }
    if (Test-Path $links[1]) { throw 'desktop shortcut was not asked for' }
} finally {
    if ($installed) {
        Start-Process "$Folder\unins000.exe" -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART' -Wait
        # The uninstaller continues in a copy of itself.
        for ($i = 0; $i -lt 60 -and (Test-Path $Folder); $i++) { Start-Sleep 1 }
    }
}
$left = @($keys) + $links + $Folder | Where-Object { Test-Path $_ }
if ($left) { throw "left after uninstall: $left" }
'uninstalled: no files, shortcuts or registry keys left'
