[CmdletBinding()]
param(
    [ValidateSet('Install','Status','Uninstall')][string]$Action = 'Install',
    [string]$SourceDirectory
)
$ErrorActionPreference = 'Stop'
$installDir = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'FastFs\Startup'
$agent = Join-Path $installDir 'fastfs-agent.exe'
$regPath = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$regName = 'FastFsStartup'
$entry = '"' + $agent + '"'
function Get-OwnedProcess {
    Get-Process -Name 'fastfs-agent' -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $agent }
}
$registered = (Get-ItemProperty -LiteralPath $regPath -ErrorAction SilentlyContinue).$regName
if ($Action -eq 'Status') {
    [pscustomobject]@{ Registered = $registered -eq $entry; Running = [bool](Get-OwnedProcess); Path = $agent }
    return
}
if ($registered -and $registered -ne $entry) { throw "Another startup entry already uses $regName" }
if ($Action -eq 'Uninstall') {
    if ($registered) { Remove-ItemProperty -LiteralPath $regPath -Name $regName }
    Get-OwnedProcess | ForEach-Object { $_.Kill(); $_.WaitForExit() }
    foreach ($file in 'fastfs-agent.exe','fastfs.exe','THIRD_PARTY_NOTICES.md','THIRD_PARTY_DEPENDENCIES.txt','RUST-STDLIB-COPYRIGHT.html','LICENSE') {
        $path = Join-Path $installDir $file
        if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path }
    }
    if ([IO.Directory]::Exists($installDir) -and ![IO.Directory]::GetFileSystemEntries($installDir).Length) {
        [IO.Directory]::Delete($installDir)
    }
    return
}
if (!$SourceDirectory) {
    $SourceDirectory = if (Test-Path (Join-Path $PSScriptRoot 'fastfs-agent.exe')) { $PSScriptRoot } else { Join-Path $PSScriptRoot 'dist\FastFs' }
}
$files = 'fastfs-agent.exe','fastfs.exe','THIRD_PARTY_NOTICES.md','THIRD_PARTY_DEPENDENCIES.txt','RUST-STDLIB-COPYRIGHT.html','LICENSE'
foreach ($file in $files) {
    if (!(Test-Path -LiteralPath (Join-Path $SourceDirectory $file) -PathType Leaf)) { throw "Missing $file in $SourceDirectory" }
}
if ($entry.Length -gt 260) { throw 'Startup executable path exceeds Run entry limit' }
[IO.Directory]::CreateDirectory($installDir) | Out-Null
foreach ($file in $files) {
    $source = Join-Path $SourceDirectory $file
    $dest = Join-Path $installDir $file
    if ((Test-Path -LiteralPath $dest) -and (Get-FileHash $source).Hash -eq (Get-FileHash $dest).Hash) { continue }
    if ($file -eq 'fastfs-agent.exe') { Get-OwnedProcess | ForEach-Object { $_.Kill(); $_.WaitForExit() } }
    Copy-Item -LiteralPath $source -Destination $dest
}
if (!(Get-OwnedProcess)) {
    $p = Start-Process -FilePath $agent -WorkingDirectory $installDir -WindowStyle Hidden -PassThru
    if ($p.WaitForExit(350)) { throw "FastFs startup agent exited ($($p.ExitCode)); another instance may already be running." }
}
if (!(Test-Path $regPath)) { New-Item $regPath | Out-Null }
New-ItemProperty -LiteralPath $regPath -Name $regName -PropertyType String -Value $entry -Force | Out-Null
Write-Output "FastFs startup app installed: $agent"
