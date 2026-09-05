param(
    [Parameter(Mandatory)][string]$Baseline,
    [Parameter(Mandatory)][string]$Candidate,
    [Parameter(Mandatory)][string]$OutputPath,
    [int]$Samples = 15,
    [int]$Warmups = 8,
    [string]$Scenario = '*',
    [switch]$Reference,
    [string]$RipgrepExecutable,
    [switch]$VerifyOnly
)
$ErrorActionPreference = 'Stop'
if ($Reference -and $RipgrepExecutable) { throw 'Choose either PowerShell or ripgrep as the reference' }
$servers = [Collections.Generic.List[Diagnostics.Process]]::new()
function Send-Measurement($Server, $Name, $Repetitions) {
    $Server.StandardInput.WriteLine((@{ Name = $Name; Repetitions = $Repetitions } | ConvertTo-Json -Compress))
    $line = $Server.StandardOutput.ReadLine()
    if ($null -eq $line) { throw 'Benchmark child exited unexpectedly' }
    $response = $line | ConvertFrom-Json
    if ($response.Error) { throw $response.Error }
    return [double]$response.Milliseconds
}
try {
    foreach ($module in @($Baseline, $Candidate)) {
        $start = [Diagnostics.ProcessStartInfo]::new((Get-Process -Id $PID).Path)
        $start.UseShellExecute = $false
        $start.CreateNoWindow = $true
        $start.RedirectStandardInput = $true
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        foreach ($arg in @('-NoProfile', '-NonInteractive', '-File', (Join-Path $PSScriptRoot 'Measure-Performance.ps1'),
                '-ModulePath', (Resolve-Path -LiteralPath $module).Path, '-OutputPath', $OutputPath, '-Server')) {
            $start.ArgumentList.Add($arg)
        }
        if ($Reference -and $servers.Count -eq 0) { $start.ArgumentList.Add('-Reference') }
        if ($RipgrepExecutable -and $servers.Count -eq 0) {
            $start.ArgumentList.Add('-RipgrepExecutable')
            $start.ArgumentList.Add((Resolve-Path -LiteralPath $RipgrepExecutable).Path)
        }
        $process = [Diagnostics.Process]::Start($start)
        $servers.Add($process)
        if ($process.StandardOutput.ReadLine() -ne 'ready') {
            throw "Benchmark child did not start: $($process.StandardError.ReadToEnd())"
        }
    }
    $names = @('ls-empty', 'ls-2000', 'ls-formatted', 'ls-recursive', 'ls-head10',
        'find-all', 'find-filtered', 'find-missing', 'touch-one', 'touch-500',
        'cat-small', 'cat-many-files', 'cat-5mb', 'cat-formatted', 'cat-head8000', 'cat-unicode',
        'sed-early', 'sed-late', 'sed-million-lines', 'sed-open-range',
        'rg-small', 'rg-fixed', 'rg-regex', 'rg-count', 'rg-files', 'rg-tree', 'rg-tree-regex', 'rg-head8000', 'rg-missing',
        'head-ascii', 'head-unicode', 'head-lines')
    if ($Scenario -like '*cargo*') { $names = @('rg-cargo-full', 'rg-cargo-head8000') }
    if ($RipgrepExecutable) { $names = @('rg-cargo-full', 'rg-cargo-head8000') }
    if ($Reference) {
        $names = @('ls-2000', 'ls-formatted', 'ls-recursive', 'find-filtered', 'touch-one', 'touch-500',
            'cat-small', 'cat-many-files', 'cat-5mb', 'cat-formatted', 'cat-head8000', 'cat-unicode',
            'sed-early', 'sed-late', 'sed-million-lines', 'sed-open-range', 'rg-small', 'rg-fixed', 'rg-regex', 'head-lines')
    }
    $results = foreach ($name in $names) {
        if ($name -notlike $Scenario) { continue }
        if ($VerifyOnly) {
            # Parallel rg can return different valid prefixes depending on which
            # worker finishes first. Its full output is compared instead.
            if ($name -like 'rg-*head*') { continue }
            $signatures = foreach ($server in $servers) {
                $server.StandardInput.WriteLine((@{ Name = $name; Verify = $true } | ConvertTo-Json -Compress))
                $signature = $server.StandardOutput.ReadLine() | ConvertFrom-Json
                if ($signature.Error) { throw $signature.Error }
                $signature
            }
            if ($signatures[0].Digest -ne $signatures[1].Digest) { throw "Output differs: $name" }
            Write-Host "$name : identical ($($signatures[0].Count) objects)"
            [pscustomobject]@{ Scenario = $name; Identical = $true; Count = $signatures[0].Count; Digest = $signatures[0].Digest }
            continue
        }
        # Import is excluded and both versions stay resident. Only one performs
        # timed work at a time. Alternate order to reduce thermal/cache drift.
        $oldWarmup = Send-Measurement $servers[0] $name $Warmups
        $newWarmup = Send-Measurement $servers[1] $name $Warmups
        $repetitions = [int][Math]::Clamp([Math]::Ceiling(10 / [Math]::Max($oldWarmup, $newWarmup)), 1, 20)
        $times = @([Collections.Generic.List[double]]::new(), [Collections.Generic.List[double]]::new())
        for ($i = 0; $i -lt $Samples; $i++) {
            foreach ($index in $(if ($i % 2) { @(1, 0) } else { @(0, 1) })) {
                $times[$index].Add((Send-Measurement $servers[$index] $name $repetitions))
            }
        }
        $middle = [int][Math]::Floor($Samples / 2)
        $a = @($times[0] | Sort-Object)[$middle]
        $b = @($times[1] | Sort-Object)[$middle]
        Write-Host ('{0,-22} {1,10:F3} -> {2,10:F3} ms ({3:F2}x)' -f $name, $a, $b, ($a / $b))
        [pscustomobject]@{ Scenario = $name; BaselineMs = $a; CandidateMs = $b; Speedup = $a / $b; Repetitions = $repetitions;
            BaselineSamples = @($times[0]); CandidateSamples = @($times[1]) }
    }
    [pscustomobject]@{ Baseline = $Baseline; Candidate = $Candidate; Reference = [bool]$Reference; RipgrepExecutable = $RipgrepExecutable; Results = @($results) } |
        ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $OutputPath -Encoding utf8NoBOM
} finally {
    foreach ($server in $servers) {
        if (-not $server.HasExited) {
            $server.StandardInput.WriteLine('{"Name":"exit"}')
            if (-not $server.WaitForExit(10000)) { $server.Kill(); $server.WaitForExit() }
        }
        $server.Dispose()
    }
}
