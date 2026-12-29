# Run by win-package.bat after the release build: stages SharpCut with its DLLs and licences,
# zips it, unpacks the zip into a clean folder and runs an export there without FFmpeg on PATH.
param([Parameter(Mandatory = $true)][string]$TestVideo, [string]$VCRedist = $env:SHARPCUT_VCREDIST)
$ErrorActionPreference = 'Stop'
$ws = Split-Path $PSScriptRoot
$Target = $env:CARGO_TARGET_DIR
$ffmpeg = $env:FFMPEG_DIR
if (-not $Target -or -not $ffmpeg) { throw 'run through scripts\win-package.bat' }
$root = if ($env:SHARPCUT_PKG_DIR) { $env:SHARPCUT_PKG_DIR } else { "$Target\package" }
$Version = (Select-String -Path "$ws\Cargo.toml" -Pattern '^version = "(.*)"').Matches[0].Groups[1].Value
if (-not (Get-Command dumpbin -ErrorAction SilentlyContinue)) { throw 'dumpbin not found: set SHARPCUT_VCVARS' }
if (-not (Test-Path "$ffmpeg\licenses\LIBRARY-SOURCES.txt")) { throw "FFMPEG_DIR: no licenses folder in $ffmpeg (package with the build of scripts/build-ffmpeg-windows.sh)" }
if (-not (Test-Path $TestVideo)) { throw "no test video at $TestVideo" }
$iscc = $env:SHARPCUT_ISCC
if (-not $iscc) { $iscc = (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source }
if (-not $iscc) {
    $iscc = "$env:LOCALAPPDATA\Programs", ${env:ProgramFiles(x86)}, $env:ProgramFiles |
        ForEach-Object { "$_\Inno Setup 6\ISCC.exe" } | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $iscc -or -not (Test-Path $iscc)) { throw 'Inno Setup 6 not found: set SHARPCUT_ISCC to ISCC.exe' }
$app = "$Target\release\sharpcut-app.exe"
$headers = dumpbin /nologo /headers $app
$arch, $triple = if ($headers -match 'AA64 machine') { 'arm64', 'aarch64-pc-windows-msvc' }
    elseif ($headers -match '8664 machine') { 'x64', 'x86_64-pc-windows-msvc' }
    else { throw "dumpbin does not see an x64 or ARM64 program in $app" }
$name = "SharpCut-$Version-windows-$arch"
$stage = "$root\pkg-stage\$name"
$zip = "$root\pkg-stage\$name.zip"
Remove-Item -Recurse -Force "$root\pkg-stage", "$root\pkg-test" -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$stage\licenses" | Out-Null

# The installer runs this file elevated: only Microsoft's own may go in.
if (-not $VCRedist -and $env:VCToolsRedistDir) { $VCRedist = Join-Path $env:VCToolsRedistDir "vc_redist.$arch.exe" }
if (-not $VCRedist -or -not (Test-Path -LiteralPath $VCRedist)) { throw "no vc_redist.$arch.exe at '$VCRedist' (set SHARPCUT_VCREDIST)" }
$signature = Get-AuthenticodeSignature -LiteralPath $VCRedist
if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch '(^|, )O=Microsoft Corporation(,|$)') {
    throw "$VCRedist is not signed by Microsoft: $($signature.Status) $($signature.SignerCertificate.Subject)"
}
$info = (Get-Item -LiteralPath $VCRedist).VersionInfo
if ($info.ProductName -notmatch "Visual C\+\+.*Redistributable \($arch\)") { throw "$VCRedist is not the $arch runtime setup: $($info.ProductName)" }
$redist = [version]$info.FileVersion
$toolset = [version]$env:VCToolsVersion.TrimEnd('\')
if ($redist.Major -ne $toolset.Major -or $redist.Minor -lt $toolset.Minor) { throw "runtime $redist is older than the compiler $toolset" }
$runtime = 'MSVCP140.dll', 'MSVCP140_1.dll', 'VCRUNTIME140.dll', 'VCRUNTIME140_1.dll'

# SHARPCUT_PKG_NOTICES: RUST-CRATES.txt and SOURCE.txt made elsewhere, for a tree without Git or Python.
$pkg = $env:SHARPCUT_PKG_NOTICES
if (-not $pkg) {
    foreach ($tool in 'git', 'python') {
        if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) { throw "missing tool: $tool (put it on PATH)" }
    }
    # Windows ships a python.exe that only points at the Store.
    if ((cmd /c "python -c 1 >nul 2>&1 && echo ok") -ne 'ok') { throw 'missing tool: python (install Python 3 and put it on PATH)' }
    $pkg = "$root\pkg-stage"
    # The licence list reads `cargo metadata --offline`, which wants dev-dependencies too: a build does not fetch them.
    cargo fetch --manifest-path "$ws\Cargo.toml" --target $triple
    if ($LASTEXITCODE -ne 0) { throw 'cargo fetch failed' }
    python -I "$ws\scripts\third-party-licenses.py" $triple "$pkg\RUST-CRATES.txt"
    if ($LASTEXITCODE -ne 0) { throw 'third-party-licenses.py failed' }
    $commit = git -C $ws rev-parse --short HEAD
    if ($LASTEXITCODE -ne 0) { throw 'packaging needs a Git checkout (for the commit in SOURCE.txt)' }
    (Get-Content -Raw "$ws\packaging\SOURCE.txt").Replace('@VERSION@', $Version).Replace('@COMMIT@', $commit) |
        Set-Content "$pkg\SOURCE.txt"
}

$config = (& "$ffmpeg\bin\ffmpeg.exe" -hide_banner -buildconf) -join "`n"
if ($LASTEXITCODE -ne 0) { throw "ffmpeg -buildconf failed: $LASTEXITCODE" }
if ($config -match '--enable-nonfree') { throw 'this FFmpeg build is --enable-nonfree and must not be distributed' }

Copy-Item $app "$stage\SharpCut.exe"
$queue = @("$stage\SharpCut.exe")
while ($queue.Count) {
    $file, $queue = $queue
    foreach ($line in (dumpbin /nologo /dependents $file)) {
        if ($line -notmatch '^\s+(\S+\.dll)\s*$') { continue }
        $dll = $Matches[1]
        if ((Test-Path "$stage\$dll") -or $runtime -contains $dll) { continue }
        if (Test-Path "$ffmpeg\bin\$dll") {
            Copy-Item "$ffmpeg\bin\$dll" $stage
            $queue = @($queue) + "$stage\$dll"
        } elseif ($dll -match '^(vcruntime|msvcp|concrt|vccorlib|vcomp|mfc)' -or ($dll -notmatch '^api-ms-' -and -not (Test-Path "$env:SystemRoot\System32\$dll"))) {
            throw "$dll is needed by $file and is not a Windows DLL"
        }
    }
}
if (-not ((dumpbin /nologo /headers "$stage\SharpCut.exe") -match 'subsystem \(Windows GUI\)')) { throw 'SharpCut.exe opens a console' }

Copy-Item "$ws\LICENSE" "$stage\LICENSE.txt"
Copy-Item "$ws\NOTICE" "$stage\NOTICE.txt"
Copy-Item "$ws\docs\THIRD_PARTY.md", "$pkg\RUST-CRATES.txt", "$pkg\SOURCE.txt" "$stage\licenses"
Copy-Item -Recurse "$ffmpeg\licenses\*" "$stage\licenses"

@"
SharpCut needs the Microsoft Visual C++ runtime ($arch), $($redist.Major).$($redist.Minor) or newer.
If SharpCut does not start, install it: https://aka.ms/vc14/vc_redist.$arch.exe
"@ | Set-Content "$stage\RUNTIME.txt"

Compress-Archive -Path $stage -DestinationPath $zip

$clean = "$root\pkg-test"
Expand-Archive $zip $clean
$extension = [IO.Path]::GetExtension($TestVideo)
Copy-Item $TestVideo "$clean\input$extension"
$env:PATH = "$env:SystemRoot\System32;$env:SystemRoot"
$env:SHARPCUT_CONFIG_DIR = "$clean\config"
$env:SHARPCUT_DATA_DIR = "$clean\data"
$env:SHARPCUT_CACHE_DIR = "$clean\cache"
$run = Start-Process "$clean\$name\SharpCut.exe" -ArgumentList '--export-smoke', "$clean\out", "$clean\input$extension" `
    -Wait -PassThru -NoNewWindow -RedirectStandardOutput "$clean\stdout.txt" -RedirectStandardError "$clean\stderr.txt"
Get-Content "$clean\stdout.txt", "$clean\stderr.txt"
if ($run.ExitCode -ne 0) { throw "export in the clean folder failed: $($run.ExitCode)" }
Get-ChildItem "$clean\out" | ForEach-Object { "exported $($_.Name) $($_.Length)" }
Get-ChildItem -Recurse -File $stage | ForEach-Object { "packed $($_.FullName.Substring($stage.Length + 1)) $($_.Length)" }

& $iscc /Qp "/DArch=$arch" "/DSourceDir=$stage" "/DVCRedist=$VCRedist" "/DAppVersion=$Version" "/O$root\pkg-stage" "$ws\packaging\windows\SharpCut.iss"
if ($LASTEXITCODE -ne 0) { throw "ISCC failed: $LASTEXITCODE" }
& "$PSScriptRoot\win-installer-test.ps1" -Setup "$root\pkg-stage\$name-setup.exe" -Folder "$clean\installed" -TestVideo "$clean\input$extension"
