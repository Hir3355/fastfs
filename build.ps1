[CmdletBinding()]
param(
    [ValidateSet('Debug', 'Release')]
    [string]$Configuration = 'Release'
)

$ErrorActionPreference = 'Stop'
$projectRoot = $PSScriptRoot
$rustProfile = if ($Configuration -eq 'Release') { 'release' } else { 'debug' }
$cargoArguments = @('build', '--locked', '--package', 'fastfs')
if ($Configuration -eq 'Release') {
    $cargoArguments += '--release'
}

$powerShellProject = Join-Path $projectRoot 'powershell\FastFs.PowerShell\FastFs.PowerShell.csproj'
$manifest = Import-PowerShellDataFile -LiteralPath (Join-Path $projectRoot 'powershell\FastFs.PowerShell\FastFs.psd1')
$projectVersion = ([xml][IO.File]::ReadAllText($powerShellProject)).Project.PropertyGroup.Version
$metadata = & cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw 'Cargo のバージョン情報を取得できませんでした' }
$rustVersion = ($metadata.packages | Where-Object name -eq 'fastfs').version
if (!$rustVersion -or $rustVersion -cne $manifest.ModuleVersion -or $rustVersion -cne $projectVersion) {
    throw "FastFs のバージョンが一致しません: Cargo=$rustVersion, psd1=$($manifest.ModuleVersion), csproj=$projectVersion"
}

& cargo @cargoArguments
if ($LASTEXITCODE -ne 0) {
    throw "cargo build が終了コード $LASTEXITCODE で失敗しました"
}

$powerShellHome = Split-Path -Parent (Get-Process -Id $PID).Path
& dotnet build $powerShellProject '--configuration' $Configuration "-p:PowerShellHome=$powerShellHome"
if ($LASTEXITCODE -ne 0) {
    throw "dotnet build が終了コード $LASTEXITCODE で失敗しました"
}

$moduleDirectory = Join-Path $projectRoot 'dist\FastFs'
New-Item -ItemType Directory -Path $moduleDirectory -Force | Out-Null
$obsoleteFormatFile = Join-Path $moduleDirectory 'FastFs.Format.ps1xml'
if (Test-Path -LiteralPath $obsoleteFormatFile) {
    Remove-Item -LiteralPath $obsoleteFormatFile
}
$managedOutput = Join-Path $projectRoot "powershell\FastFs.PowerShell\bin\$Configuration\net10.0"
$rustLibrary = Join-Path $projectRoot "target\$rustProfile\fastfs.dll"
$rustSysroot = (& rustc --print sysroot).Trim()
if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($rustSysroot)) {
    throw 'Rustツールチェーンのsysrootを取得できませんでした'
}
$rustStdCopyright = Join-Path $rustSysroot 'share\doc\rust\COPYRIGHT-library.html'
if (-not (Test-Path -LiteralPath $rustStdCopyright -PathType Leaf)) {
    throw "Rust標準ライブラリの著作権通知が見つかりません: $rustStdCopyright。Rustのドキュメントコンポーネントをインストールしてください"
}

Copy-Item -LiteralPath $rustLibrary -Destination $moduleDirectory
Copy-Item -LiteralPath (Join-Path $projectRoot "target\$rustProfile\fastfs-cli.exe") -Destination (Join-Path $moduleDirectory 'fastfs.exe')
Copy-Item -LiteralPath (Join-Path $projectRoot "target\$rustProfile\fastfs-agent.exe") -Destination $moduleDirectory
Copy-Item -LiteralPath (Join-Path $projectRoot 'startup.ps1') -Destination $moduleDirectory
Copy-Item -LiteralPath (Join-Path $managedOutput 'FastFs.PowerShell.dll') -Destination $moduleDirectory
Copy-Item -LiteralPath (Join-Path $projectRoot 'powershell\FastFs.PowerShell\FastFs.psd1') -Destination $moduleDirectory
Copy-Item -LiteralPath (Join-Path $projectRoot 'powershell\FastFs.PowerShell\FastFs.psm1') -Destination $moduleDirectory
Copy-Item -LiteralPath (Join-Path $projectRoot 'LICENSE') -Destination $moduleDirectory
Copy-Item -LiteralPath (Join-Path $projectRoot 'THIRD_PARTY_NOTICES.md') -Destination $moduleDirectory
& (Join-Path $projectRoot 'scripts\generate-dependency-notices.ps1') `
    -OutputPath (Join-Path $moduleDirectory 'THIRD_PARTY_DEPENDENCIES.txt')
Copy-Item -LiteralPath $rustStdCopyright `
    -Destination (Join-Path $moduleDirectory 'RUST-STDLIB-COPYRIGHT.html')

Write-Output "FastFs モジュールを生成しました: $moduleDirectory"
