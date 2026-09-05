[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Baseline,
    [Parameter(Mandatory)][string]$Candidate,
    [Parameter(Mandatory)][string]$OutputDirectory,
    [ValidateRange(3, 1001)][int]$Samples = 21,
    [string]$Scenario = '*',
    [switch]$Reference,
    [string]$RipgrepExecutable,
    [switch]$VerifyOnly
)

$ErrorActionPreference = 'Stop'
if ($Reference -and $RipgrepExecutable) { throw 'Choose either PowerShell or ripgrep as the reference' }
$outputRoot = [IO.Path]::GetFullPath($OutputDirectory)
[IO.Directory]::CreateDirectory($outputRoot) | Out-Null
$compilerNames = @('cargo', 'rustc', 'rustdoc', 'clippy-driver', 'link', 'lld-link', 'rust-lld',
    'cl', 'MSBuild', 'dotnet', 'cmake', 'ninja', 'build-script-build')
# sccache can be a permanently idle server. Compiler/cargo processes are the
# active-state gate; new sccache processes still invalidate overlapping attempts.
$eventNames = @($compilerNames) + 'sccache'
$query = 'SELECT * FROM Win32_ProcessStartTrace WHERE ' +
    (($eventNames | ForEach-Object { "ProcessName = '$_.exe'" }) -join ' OR ')
$source = 'FastFs.Performance.BuildStarts.' + [guid]::NewGuid().ToString('N')
$buildEvents = [Collections.Generic.List[object]]::new()
$attempts = [Collections.Generic.List[object]]::new()
$lastBusy = [DateTime]::UtcNow
$monitorStarted = $lastBusy
$pwsh = (Get-Process -Id $PID).Path

function Receive-BuildStarts {
    foreach ($event in @(Get-Event -SourceIdentifier $source -ErrorAction SilentlyContinue)) {
        $trace = $event.SourceEventArgs.NewEvent
        $started = if ($trace.TIME_CREATED) {
            [DateTime]::FromFileTimeUtc([long]$trace.TIME_CREATED)
        } else {
            $event.TimeGenerated.ToUniversalTime()
        }
        $buildEvents.Add([pscustomobject]@{
            TimeUtc = $started
            Process = [string]$trace.ProcessName
            ProcessId = [int]$trace.ProcessID
            ParentId = [int]$trace.ParentProcessID
        })
        $script:lastBusy = [DateTime]::UtcNow
        Remove-Event -EventIdentifier $event.EventIdentifier
    }
}

function Get-ActiveCompilers {
    @(Get-Process -Name $compilerNames -ErrorAction SilentlyContinue |
        ForEach-Object { [pscustomobject]@{ Name = $_.ProcessName; Id = $_.Id } })
}

function Wait-ForQuiet {
    $reported = $false
    while ($true) {
        Receive-BuildStarts
        $active = @(Get-ActiveCompilers)
        if ($active.Count -gt 0) {
            $script:lastBusy = [DateTime]::UtcNow
            if (-not $reported) {
                Write-Host ('Waiting for builds: ' + (($active | ForEach-Object { "$($_.Name)($($_.Id))" }) -join ', '))
                $reported = $true
            }
        } elseif (([DateTime]::UtcNow - $script:lastBusy).TotalSeconds -ge 5) {
            return
        }
        [Threading.Thread]::Sleep(250)
    }
}

function Save-Audit {
    [pscustomobject]@{
        Observer = 'Win32_ProcessStartTrace plus active-process snapshots'
        StartedUtc = $monitorStarted
        QuietSeconds = 5
        EventProcesses = $eventNames
        ActiveProcesses = $compilerNames
        BuildStarts = @($buildEvents)
        Attempts = @($attempts)
    } | ConvertTo-Json -Depth 7 | Set-Content -LiteralPath (Join-Path $outputRoot 'build-monitor.json') -Encoding utf8NoBOM
}

try {
    Register-CimIndicationEvent -Namespace root/cimv2 -Query $query -SourceIdentifier $source -ErrorAction Stop | Out-Null
    Write-Host 'Build process-start monitoring active.'
    $names = @('ls-empty','ls-2000','ls-formatted','ls-recursive','ls-head10','find-all','find-filtered','find-missing',
        'touch-one','touch-500','cat-small','cat-many-files','cat-5mb','cat-formatted','cat-head8000','cat-unicode',
        'sed-early','sed-late','sed-million-lines','sed-open-range','rg-small','rg-fixed','rg-regex','rg-count',
        'rg-files','rg-tree','rg-tree-regex','rg-head8000','rg-missing','head-ascii','head-unicode','head-lines',
        'rg-cargo-full','rg-cargo-head8000')
    if ($Reference) {
        $names = @('ls-2000','ls-formatted','ls-recursive','find-filtered','touch-one','touch-500','cat-small',
            'cat-many-files','cat-5mb','cat-formatted','cat-head8000','cat-unicode','sed-early','sed-late',
            'sed-million-lines','sed-open-range','rg-small','rg-fixed','rg-regex','head-lines')
    }
    if ($RipgrepExecutable) { $names = @('rg-cargo-full','rg-cargo-head8000') }
    if ($VerifyOnly) { $names = @($names | Where-Object { $_ -notlike 'rg-*head*' }) }
    $queue = [Collections.Generic.Queue[string]]::new()
    foreach ($name in $names) { if ($name -like $Scenario) { $queue.Enqueue($name) } }
    if ($queue.Count -eq 0) { throw "No benchmark scenarios match '$Scenario'" }
    $accepted = @{}
    while ($queue.Count -gt 0) {
        $name = $queue.Dequeue()
        Wait-ForQuiet
        $activeBefore = @(Get-ActiveCompilers)
        if ($activeBefore.Count -gt 0) {
            $queue.Enqueue($name)
            $script:lastBusy = [DateTime]::UtcNow
            continue
        }
        $started = [DateTime]::UtcNow
        $attemptPath = Join-Path $outputRoot ("attempt-{0:D3}-{1}.json" -f $attempts.Count, $name)
        $start = [Diagnostics.ProcessStartInfo]::new($pwsh)
        $start.UseShellExecute = $false
        $start.CreateNoWindow = $true
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        $count = if ($name -like '*cargo*') { 7 } else { $Samples }
        $warmups = if ($name -like '*cargo*' -or $Reference) { 3 } else { 8 }
        foreach ($arg in @('-NoProfile','-NonInteractive','-File', (Join-Path $PSScriptRoot 'Compare-Performance.ps1'),
                '-Baseline', (Resolve-Path -LiteralPath $Baseline).Path,
                '-Candidate', (Resolve-Path -LiteralPath $Candidate).Path,
                '-OutputPath', $attemptPath, '-Scenario', $name, '-Samples', "$count", '-Warmups', "$warmups")) {
            $start.ArgumentList.Add($arg)
        }
        if ($Reference) { $start.ArgumentList.Add('-Reference') }
        if ($RipgrepExecutable) {
            $start.ArgumentList.Add('-RipgrepExecutable')
            $start.ArgumentList.Add((Resolve-Path -LiteralPath $RipgrepExecutable).Path)
        }
        if ($VerifyOnly) { $start.ArgumentList.Add('-VerifyOnly') }
        $process = [Diagnostics.Process]::Start($start)
        try {
            $stdout = $process.StandardOutput.ReadToEndAsync()
            $stderr = $process.StandardError.ReadToEndAsync()
            while (-not $process.WaitForExit(200)) { Receive-BuildStarts }
            $output = $stdout.GetAwaiter().GetResult()
            $errorText = $stderr.GetAwaiter().GetResult()
            if ($process.ExitCode -ne 0) { throw "$name failed: $errorText $output" }
        } finally {
            if (-not $process.HasExited) { $process.Kill($true); $process.WaitForExit() }
            $process.Dispose()
        }
        [Threading.Thread]::Sleep(1000)
        Receive-BuildStarts
        $ended = [DateTime]::UtcNow
        $active = @(Get-ActiveCompilers)
        $overlap = @($buildEvents | Where-Object { $_.TimeUtc -ge $started -and $_.TimeUtc -le $ended })
        $attempt = [pscustomobject]@{
            Scenario = $name; StartUtc = $started; EndUtc = $ended; ResultFile = [IO.Path]::GetFileName($attemptPath)
            Accepted = ($overlap.Count -eq 0 -and $active.Count -eq 0)
            OverlappingBuildStarts = $overlap; ActiveBefore = $activeBefore; ActiveAfter = $active
        }
        $attempts.Add($attempt)
        if ($attempt.Accepted) {
            $accepted[$name] = $attempt
            $output.TrimEnd() | Write-Host
        } else {
            Write-Host "$name rejected: concurrent build detected; remeasuring after it finishes."
            $queue.Enqueue($name)
        }
        # An indication arriving late can invalidate an earlier provisional row.
        if ($queue.Count -eq 0) {
            [Threading.Thread]::Sleep(1000)
            Receive-BuildStarts
        }
        foreach ($previous in @($accepted.Values)) {
            if (@($buildEvents | Where-Object { $_.TimeUtc -ge $previous.StartUtc -and $_.TimeUtc -le $previous.EndUtc }).Count -gt 0) {
                $previous.Accepted = $false
                $accepted.Remove($previous.Scenario)
                $queue.Enqueue($previous.Scenario)
                Write-Host "$($previous.Scenario) rejected by a delayed build-start event."
            }
        }
        Save-Audit
    }
    $results = foreach ($name in $names) {
        if ($accepted.ContainsKey($name)) {
            $path = Join-Path $outputRoot $accepted[$name].ResultFile
            (Get-Item -LiteralPath $path) | Out-Null
            $result = [IO.File]::ReadAllText($path) | ConvertFrom-Json
            $result.Results
        }
    }
    [pscustomobject]@{ Reference = [bool]$Reference; RipgrepExecutable = $RipgrepExecutable; VerifyOnly = [bool]$VerifyOnly; Results = @($results) } |
        ConvertTo-Json -Depth 7 | Set-Content -LiteralPath (Join-Path $outputRoot 'results.json') -Encoding utf8NoBOM
    Write-Host "Accepted $($accepted.Count) cases with no overlapping compiler processes."
} finally {
    Receive-BuildStarts
    Save-Audit
    Unregister-Event -SourceIdentifier $source -ErrorAction SilentlyContinue
    Get-Event -SourceIdentifier $source -ErrorAction SilentlyContinue | Remove-Event
}
