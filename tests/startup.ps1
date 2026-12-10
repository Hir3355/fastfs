# Integration check for an already installed agent. Does not install/start/stop it.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$cli = Join-Path $root 'dist\FastFs\fastfs.exe'
$tmp = [IO.Directory]::CreateTempSubdirectory('FastFs-startup-test-').FullName
Push-Location $tmp
try {
    $name = 'file with spaces.txt'
    [IO.File]::WriteAllText((Join-Path $tmp $name), "first`nfn execute`nlast")
    foreach ($argv in @(
        @('rg','-n','fn execute',$name), @('sed','-n','2p',$name),
        @('cat',$name), @('find','.','-name','*.txt'), @('ls','.'),
        @('rg','missing',$name), @('cat','absent.txt')
    )) {
        $want = @(& $cli @argv 2>$null)
        $status = $LASTEXITCODE
        $got = @(& $cli --resident @argv 2>$null)
        if ($LASTEXITCODE -ne $status -or ($got -join "`n") -cne ($want -join "`n")) {
            throw "Resident mismatch: $argv"
        }
    }
    & $cli --resident touch forbidden.txt 2>$null
    if ($LASTEXITCODE -eq 0 -or (Test-Path -LiteralPath 'forbidden.txt')) { throw 'unexpected write' }
    Write-Output 'Resident integration checks passed'
} finally {
    Pop-Location
    [IO.File]::Delete((Join-Path $tmp 'file with spaces.txt'))
    [IO.Directory]::Delete($tmp)
}
