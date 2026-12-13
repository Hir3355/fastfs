@echo off
setlocal DisableDelayedExpansion
set "FASTFS_SETUP_FILE=%~f0"
pushd "%SystemRoot%\System32" || exit /b 1
"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "$ErrorActionPreference='Stop'; try { $body=[IO.File]::ReadAllText($env:FASTFS_SETUP_FILE); & ([scriptblock]::Create(($body -split '(?m)^:powershell\r?$',2)[1])) } catch { [Console]::Error.WriteLine($_.Exception.Message); exit 1 }"
set "result=%errorlevel%"
popd
if not "%result%"=="0" echo Installation failed. Close running FastFs clients before retrying an update.
if /i not "%~1"=="--no-pause" pause
exit /b %result%

:powershell
function Get-Sha256([string]$path) {
    $stream = [IO.File]::OpenRead($path)
    $hash = [Security.Cryptography.SHA256]::Create()
    try {
        [BitConverter]::ToString($hash.ComputeHash($stream)).Replace('-', '')
    } finally {
        $hash.Dispose()
        $stream.Dispose()
    }
}

if ([Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') {
    throw 'FastFs requires Windows x64.'
}
$destination = Join-Path $env:USERPROFILE 'FastFs'
$headers = @{ 'User-Agent' = 'FastFs-MCP-Installer' }
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
Write-Host 'Checking the latest FastFs release...'
$release = Invoke-RestMethod -UseBasicParsing -Headers $headers -Uri 'https://api.github.com/repos/Hir3355/fastfs/releases/latest'
if ($release.tag_name -cnotmatch '^v[0-9]+\.[0-9]+\.[0-9]+$') { throw 'Invalid release version.' }
$version = $release.tag_name.Substring(1)
$name = "FastFs-$version-win-x64.zip"
$assets = @($release.assets | Where-Object { $_.name -ceq $name })
if ($assets.Count -ne 1 -or $assets[0].digest -notmatch '^sha256:([a-f0-9]{64})$') {
    throw 'No verifiable Windows x64 archive found.'
}
$expected = $Matches[1]
$base = 'https://github.com/Hir3355/fastfs/releases/download'
$files = 'LICENSE', 'RUST-STDLIB-COPYRIGHT.html', 'THIRD_PARTY_NOTICES.md', 'THIRD_PARTY_DEPENDENCIES.txt', 'fastfs.exe'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$null = [IO.Directory]::CreateDirectory($destination)
if (![IO.File]::Exists((Join-Path $destination 'fastfs.exe')) -and
    [IO.Directory]::GetFileSystemEntries($destination).Length) {
    throw "Please choose an empty folder for FastFs by moving existing files out of $destination."
}
$stage = Join-Path $destination ('.setup-' + [guid]::NewGuid().ToString('N'))
$null = New-Item -Path $stage -ItemType Directory -ErrorAction Stop
try {
    Write-Host "Downloading FastFs $version..."
    $zip = Join-Path $stage $name
    $ProgressPreference = 'SilentlyContinue'
    Invoke-WebRequest -UseBasicParsing -Headers $headers -Uri "$base/v$version/$name" -OutFile $zip
    if ((Get-Sha256 $zip) -ne $expected) {
        throw 'FastFs ZIP checksum mismatch.'
    }
    $archive = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        foreach ($file in $files) {
            $entry = $archive.GetEntry($file)
            if (!$entry) { throw "Missing file: $file" }
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $stage $file))
        }
    } finally {
        $archive.Dispose()
    }
    $exe = Join-Path $stage 'fastfs.exe'
    if ((& $exe --version) -cne "fastfs $version" -or $LASTEXITCODE -ne 0) {
        throw 'FastFs version check failed.'
    }
    foreach ($file in $files) {
        $source = Join-Path $stage $file
        $target = Join-Path $destination $file
        if ([IO.File]::Exists($target)) {
            if ((Get-Sha256 $source) -eq (Get-Sha256 $target)) { continue }
            [IO.File]::Replace($source, $target, (Join-Path $stage "$file.old"))
        } else {
            [IO.File]::Move($source, $target)
        }
    }
    Write-Host "FastFs $version installed: $destination\fastfs.exe"
} finally {
    Remove-Item -LiteralPath $stage -Recurse
}
