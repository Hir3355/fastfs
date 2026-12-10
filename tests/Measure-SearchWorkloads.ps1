[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$BaselineManifest,
    [Parameter(Mandatory)][string]$CandidateManifest,
    [Parameter(Mandatory)][string]$TempRoot,
    [Parameter(Mandatory)][string]$SessionsRoot,
    [Parameter(Mandatory)][string]$Pattern,
    [ValidateRange(1,51)][int]$Samples = 5,
    [switch]$OnlyRg
)
$ErrorActionPreference = 'Stop'
$versions = @((Resolve-Path -LiteralPath $BaselineManifest).Path, (Resolve-Path -LiteralPath $CandidateManifest).Path)
$engineNames = @('cargo','rustc','clippy-driver','rust-lld','lld-link','link','build-script-build')
$source = 'FastFsSearchBench.' + [guid]::NewGuid().ToString('N')
$query = 'SELECT * FROM Win32_ProcessStartTrace WHERE ' +
    (($engineNames | ForEach-Object { "ProcessName = '$_.exe'" }) -join ' OR ')
$pwsh = (Get-Process -Id $PID).Path
# Keep the target user's actual PowerShell pipelines. Neither session text nor
# file names are sent to the parent; use hashes for order-independent rg checks.
$measure = {
    param($Manifest,$TempRoot,$SessionsRoot,$Pattern,$OnlyRg)
    $ErrorActionPreference = 'Stop'
    $null = Import-Module $Manifest -Force -ErrorAction Stop
    $null = fastfs ls $Manifest
    $t = [Diagnostics.Stopwatch]::new()
    function Measure-Result([scriptblock]$Run) {
        $t.Restart()
        $result = & $Run
        $t.Stop()
        $rows = @($result -split '\r?\n' | Where-Object { $_ -ne '' })
        $bytes = [Text.Encoding]::UTF8.GetBytes(($rows | Sort-Object -CaseSensitive) -join "`n")
        [pscustomobject]@{
            Ms = $t.Elapsed.TotalMilliseconds
            Rows = $rows.Count
            Digest = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes))
        }
    }
    if (!$OnlyRg) {
        $temp = Measure-Result {
            & {
                fastfs find $TempRoot -name '*line*' | head 50
                fastfs find $TempRoot -name '*sqlite*' | head 50
            } 2>&1 | Out-String -Stream -Width 200 | head -c 5000
        }
    }
    $rg = Measure-Result {
        & {
            fastfs rg -n -i -m 1 -g '*.jsonl' -FilesWithMatches $Pattern $SessionsRoot | head 35
        } 2>&1 | Out-String -Stream -Width 200 | head -c 5000
    }
    if ($LASTEXITCODE -notin 0,1) { throw "rg failed: $LASTEXITCODE" }
    if (!$OnlyRg) {
        $line = Measure-Result { (fastfs find $TempRoot -name '*line*' | head 50).Path }
        $sqlite = Measure-Result { (fastfs find $TempRoot -name '*sqlite*' | head 50).Path }
    }
    [pscustomobject]@{Temp=$temp; Rg=$rg; Line=$line; Sqlite=$sqlite} | ConvertTo-Json -Compress -Depth 4
}
try {
    Register-CimIndicationEvent -Namespace root/cimv2 -Query $query -SourceIdentifier $source | Out-Null
    $rows = [Collections.Generic.List[object]]::new()
    $discarded = 0
    $cases = if ($OnlyRg) { @('Rg') } else { @('Temp','Rg','Line','Sqlite') }
    for ($i = 0; $i -le $Samples; $i++) {
        $order = if ($i % 2) { @(1,0) } else { @(0,1) }
        foreach ($n in $order) {
            do {
                while (@(Get-Process $engineNames -ErrorAction SilentlyContinue).Count) { Start-Sleep -Milliseconds 500 }
                Get-Event -SourceIdentifier $source -ErrorAction SilentlyContinue | Remove-Event
                $start = [DateTime]::UtcNow
                $raw = & $pwsh -NoProfile -NoLogo -NonInteractive -Command $measure -args $versions[$n],$TempRoot,$SessionsRoot,$Pattern,([bool]$OnlyRg)
                if ($LASTEXITCODE) { throw "Measurement process failed: $LASTEXITCODE" }
                $end = [DateTime]::UtcNow
                $active = @(Get-Process $engineNames -ErrorAction SilentlyContinue).Count
                Start-Sleep -Milliseconds 400
                $events = @(Get-Event -SourceIdentifier $source -ErrorAction SilentlyContinue | Where-Object {
                    $utc = [datetime]::FromFileTimeUtc([long]$_.SourceEventArgs.NewEvent.TIME_CREATED)
                    $utc -ge $start -and $utc -le $end
                })
                $busy = $active -or $events.Count
                if ($busy) { $discarded++; if ($discarded -ge 10) {throw 'Builds are preventing a quiet benchmark'} }
            } while ($busy)
            $data = $raw | ConvertFrom-Json
            if ($i -gt 0) {
                foreach ($case in $cases) {
                    $value = $data.$case
                    $rows.Add([pscustomobject]@{Version=$n; Case=$case; Ms=$value.Ms; Rows=$value.Rows; Digest=$value.Digest})
                }
            }
        }
    }
    foreach ($case in $cases) {
        $s = @($rows | Where-Object Case -eq $case)
        $a = @($s | Where-Object Version -eq 0 | Sort-Object Ms | ForEach-Object Ms)
        $b = @($s | Where-Object Version -eq 1 | Sort-Object Ms | ForEach-Object Ms)
        function Median($v) { ($v[[int][math]::Floor(($v.Count-1)/2)] + $v[[int][math]::Floor($v.Count/2)])/2 }
        [pscustomobject]@{Case=$case; BaselineMs=[math]::Round((Median $a),2); CandidateMs=[math]::Round((Median $b),2);
            Rows=($s.Rows | Sort-Object -Unique) -join ','; DistinctResults=@($s.Digest | Sort-Object -Unique).Count;
            Samples=$Samples; DiscardedForBuild=$discarded}
    }
} finally {
    Unregister-Event -SourceIdentifier $source -ErrorAction SilentlyContinue
    Get-Event -SourceIdentifier $source -ErrorAction SilentlyContinue | Remove-Event
}
