[CmdletBinding()]
param(
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = $PSScriptRoot
$sourceDirectory = Join-Path $projectRoot 'dist\FastFs'

if (-not $SkipBuild) {
    & (Join-Path $projectRoot 'build.ps1')
}

$manifestPath = Join-Path $sourceDirectory 'FastFs.psd1'
$manifest = Import-PowerShellDataFile -LiteralPath $manifestPath
$userProfile = [Environment]::GetFolderPath([Environment+SpecialFolder]::UserProfile)
if ([string]::IsNullOrWhiteSpace($userProfile)) {
    throw '現在のユーザーのプロファイルディレクトリを取得できませんでした'
}

$moduleDirectory = Join-Path $userProfile 'PowerShell\Modules'
$destination = Join-Path $moduleDirectory "FastFs\$($manifest.ModuleVersion)"
[IO.Directory]::CreateDirectory($destination) | Out-Null
$destinationPrefix = $destination + [IO.Path]::DirectorySeparatorChar
$loadedFromDestination = Get-Module | Where-Object {
    $_.Path -and [IO.Path]::GetFullPath($_.Path).StartsWith(
        $destinationPrefix,
        [StringComparison]::OrdinalIgnoreCase)
}
if ($loadedFromDestination) {
    throw "更新対象の FastFs が現在のプロセスで使用中です。新しいプロセスから pwsh -NoProfile -File '$PSCommandPath' -SkipBuild を実行してください"
}
$obsoleteFormatFile = Join-Path $destination 'FastFs.Format.ps1xml'
if (Test-Path -LiteralPath $obsoleteFormatFile) {
    Remove-Item -LiteralPath $obsoleteFormatFile
}
foreach ($name in @(
    'FastFs.PowerShell.dll',
    'fastfs.dll',
    'FastFs.psd1',
    'FastFs.psm1',
    'LICENSE',
    'THIRD_PARTY_NOTICES.md',
    'THIRD_PARTY_DEPENDENCIES.txt',
    'RUST-STDLIB-COPYRIGHT.html'
)) {
    Copy-Item -LiteralPath (Join-Path $sourceDirectory $name) -Destination $destination
}

# This location is independent of redirected Documents folders. Register it
# for module auto-loading without removing any existing module search paths.
$userModulePath = [Environment]::GetEnvironmentVariable('PSModulePath', 'User')
$updatedModulePath = (@($moduleDirectory) + @($userModulePath -split ';' | Where-Object { $_ -and $_ -ne $moduleDirectory })) -join ';'
if ($updatedModulePath -cne $userModulePath) {
    [Environment]::SetEnvironmentVariable('PSModulePath', $updatedModulePath, 'User')
}
$env:PSModulePath = (@($moduleDirectory) + @($env:PSModulePath -split ';' | Where-Object { $_ -and $_ -ne $moduleDirectory })) -join ';'

Write-Output "FastFs $($manifest.ModuleVersion) をインストールしました: $destination"
$cliDirectory = Join-Path $moduleDirectory 'FastFs\bin'
[IO.Directory]::CreateDirectory($cliDirectory) | Out-Null
Copy-Item -LiteralPath (Join-Path $sourceDirectory 'fastfs.exe') -Destination $cliDirectory
Write-Output "FastFs CLI: $(Join-Path $cliDirectory 'fastfs.exe')"
