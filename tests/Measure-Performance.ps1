[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ModulePath,
    [Parameter(Mandatory)][string]$OutputPath,
    [int]$Samples = 11,
    [string]$Scenario = '*',
    [switch]$Reference,
    [string]$RipgrepExecutable,
    [switch]$Server
)

$ErrorActionPreference = 'Stop'
$root = Join-Path $PSScriptRoot '..\target\performance-20260905'
$fixture = Join-Path $root 'fixture'
$flat = Join-Path $fixture 'flat'
$tree = Join-Path $fixture 'tree'
$large = Join-Path $fixture 'large.txt'
$short = Join-Path $fixture 'short-lines.txt'
$small = Join-Path $fixture 'small.txt'
$unicode = Join-Path $fixture 'unicode.txt'
$touchRoot = Join-Path $fixture 'touch'
$utf8 = [Text.UTF8Encoding]::new($false)

if (-not (Test-Path -LiteralPath (Join-Path $fixture 'ready.json'))) {
    foreach ($directory in @($flat, $tree, $touchRoot)) {
        [IO.Directory]::CreateDirectory($directory) | Out-Null
    }
    for ($i = 0; $i -lt 2000; $i++) {
        [IO.File]::WriteAllText((Join-Path $flat ('file-{0:D4}.txt' -f $i)), "file $i", $utf8)
    }
    for ($d = 0; $d -lt 40; $d++) {
        $directory = Join-Path $tree ('dir-{0:D2}' -f $d)
        [IO.Directory]::CreateDirectory($directory) | Out-Null
        for ($i = 0; $i -lt 50; $i++) {
            $extension = if ($i % 2 -eq 0) { 'txt' } else { 'log' }
            $text = ('payload ' * 100) + "`nneedle-$d-$i`n" + ('tail ' * 100)
            [IO.File]::WriteAllText((Join-Path $directory ("file-$i.$extension")), $text, $utf8)
        }
    }
    $writer = [IO.StreamWriter]::new($large, $false, $utf8, 65536)
    try {
        $payload = 'x' * 240
        for ($i = 0; $i -lt 20000; $i++) {
            $marker = if ($i % 1000 -eq 0) { 'needle' } else { 'normal' }
            $writer.WriteLine(('line-{0:D6} {1} {2}' -f $i, $marker, $payload))
        }
    } finally { $writer.Dispose() }
    [IO.File]::WriteAllText($short, ('x' + "`n") * 1000000, $utf8)
    [IO.File]::WriteAllLines($small, [string[]](1..100 | ForEach-Object { "line-$_" }), $utf8)
    [IO.File]::WriteAllText($unicode, ("日本語 e$([char]0x301) 👨‍👩‍👧‍👦 👩🏽‍💻 🇯🇵`n" * 2000), $utf8)
    for ($i = 0; $i -lt 500; $i++) {
        [IO.File]::WriteAllText((Join-Path $touchRoot ("touch-$i.txt")), 'keep', $utf8)
    }
    @{ Version = 1 } | ConvertTo-Json | Set-Content (Join-Path $fixture 'ready.json')
}

# Each process imports just one version; import and fixture setup are not timed.
Import-Module (Resolve-Path -LiteralPath $ModulePath).Path
$touchPaths = [string[]](0..499 | ForEach-Object { Join-Path $touchRoot ("touch-$_.txt") })
$manySmall = [string[]](0..49 | ForEach-Object { Join-Path $flat ('file-{0:D4}.txt' -f $_) })
$asciiText = 'a' * 100000
$unicodeText = '日本語 é 👩🏽‍💻 🇯🇵' * 5000
$cargoRoot = Join-Path $env:USERPROFILE '.cargo\registry\src'
$cargoPattern = 'ICoreWebView2WebResourceRequestedEventArgs2|RequestedSourceKind'
$cases = [ordered]@{
    'ls-empty' = { fastfs ls (Join-Path $fixture 'empty') }
    'ls-2000' = { fastfs ls $flat }
    'ls-formatted' = { fastfs ls $flat | Out-String -Stream -Width 200 }
    'ls-recursive' = { fastfs ls $tree -R }
    'ls-head10' = { fastfs ls $flat | head 10 }
    'find-all' = { fastfs find $tree -type f }
    'find-filtered' = { fastfs find $tree -name '*.txt' -type f }
    'find-missing' = { fastfs find $tree -name '*missing*' }
    'touch-one' = { fastfs touch $touchPaths[0] }
    'touch-500' = { fastfs touch $touchPaths }
    'cat-small' = { fastfs cat $small }
    'cat-many-files' = { fastfs cat $manySmall }
    'cat-5mb' = { fastfs cat $large }
    'cat-formatted' = { fastfs cat $large | Out-String -Stream -Width 200 }
    'cat-head8000' = { fastfs cat $large | Out-String -Stream -Width 200 | head -c 8000 }
    'cat-unicode' = { fastfs cat $unicode }
    'sed-early' = { fastfs sed -n '10,20p' $large }
    'sed-late' = { fastfs sed -n '19000,19020p' $large }
    'sed-million-lines' = { fastfs sed -n '990000,990020p' $short }
    'sed-open-range' = { fastfs sed -n '19000,$p' $large }
    'rg-small' = { fastfs rg -n 'line-[579]0' $small }
    'rg-fixed' = { fastfs rg -n -F 'needle' $large }
    'rg-regex' = { fastfs rg -n 'line-[0-9]+ needle' $large }
    'rg-count' = { fastfs rg -Count 'line-[0-9]+' $large }
    'rg-files' = { fastfs rg -FilesWithMatches 'needle' $tree }
    'rg-tree' = { fastfs rg -n -C 1 'needle|missing' $tree }
    'rg-tree-regex' = { fastfs rg -n 'needle-[0-9]+-[0-9]+' $tree }
    'rg-head8000' = { fastfs rg -n -C 1 'needle|missing' $tree | Out-String -Stream -Width 200 | head -c 8000 }
    'rg-missing' = { fastfs rg -F 'does-not-exist' $tree }
    'head-ascii' = { $asciiText | head -c 8000 }
    'head-unicode' = { $unicodeText | head -c 8000 }
    'head-lines' = { 1..1000 | head 10 }
    'rg-cargo-full' = { fastfs rg -n -C 12 $cargoPattern $cargoRoot | Out-String -Stream -Width 200 }
    'rg-cargo-head8000' = { fastfs rg -n -C 12 $cargoPattern $cargoRoot | Out-String -Stream -Width 200 | head -c 8000 }
}
[IO.Directory]::CreateDirectory((Join-Path $fixture 'empty')) | Out-Null
if ($Reference) {
    # These are deliberately the baseline PowerShell operations being measured.
    $cases = [ordered]@{
        'ls-2000' = { Get-ChildItem -LiteralPath $flat }
        'ls-formatted' = { Get-ChildItem -LiteralPath $flat | Out-String -Stream -Width 200 }
        'ls-recursive' = { Get-ChildItem -LiteralPath $tree -Recurse }
        'find-filtered' = { Get-ChildItem -LiteralPath $tree -Recurse -File -Filter '*.txt' }
        'touch-one' = { $item = Get-Item -LiteralPath $touchPaths[0]; $item.LastWriteTime = Get-Date; $item }
        'touch-500' = { $now = Get-Date; foreach ($path in $touchPaths) { $item = Get-Item -LiteralPath $path; $item.LastWriteTime = $now; $item } }
        'cat-small' = { Get-Content -LiteralPath $small }
        'cat-many-files' = { Get-Content -LiteralPath $manySmall }
        'cat-5mb' = { Get-Content -LiteralPath $large }
        'cat-formatted' = { Get-Content -LiteralPath $large | Out-String -Stream -Width 200 }
        'cat-head8000' = { Get-Content -LiteralPath $large | Out-String -Stream -Width 200 | head -c 8000 }
        'cat-unicode' = { Get-Content -LiteralPath $unicode }
        'sed-early' = { Get-Content -LiteralPath $large | Select-Object -Skip 9 -First 11 }
        'sed-late' = { Get-Content -LiteralPath $large | Select-Object -Skip 18999 -First 21 }
        'sed-million-lines' = { Get-Content -LiteralPath $short | Select-Object -Skip 989999 -First 21 }
        'sed-open-range' = { Get-Content -LiteralPath $large | Select-Object -Skip 18999 }
        'rg-small' = { Select-String -LiteralPath $small -Pattern 'line-[579]0' }
        'rg-fixed' = { Select-String -LiteralPath $large -SimpleMatch 'needle' }
        'rg-regex' = { Select-String -LiteralPath $large -Pattern 'line-[0-9]+ needle' }
        'head-lines' = { 1..1000 | Select-Object -First 10 }
    }
}
if ($RipgrepExecutable) {
    if ($Reference) { throw 'Choose either PowerShell or ripgrep as the reference' }
    $rgExecutable = (Resolve-Path -LiteralPath $RipgrepExecutable).Path
    # External process startup is deliberately included, as in normal shell use.
    $cases = [ordered]@{
        'rg-cargo-full' = {
            & $rgExecutable -n -C 12 --color never -- $cargoPattern $cargoRoot | Out-String -Stream -Width 200
            if ($LASTEXITCODE -gt 1) { throw "ripgrep failed with exit code $LASTEXITCODE" }
        }
        'rg-cargo-head8000' = {
            & $rgExecutable -n -C 12 --color never -- $cargoPattern $cargoRoot | Out-String -Stream -Width 200 | head -c 8000
            if ($LASTEXITCODE -gt 1) { throw "ripgrep failed with exit code $LASTEXITCODE" }
        }
    }
}
if ($Server) {
    [Console]::Out.WriteLine('ready')
    while ($null -ne ($requestLine = [Console]::ReadLine())) {
        $request = $requestLine | ConvertFrom-Json
        if ($request.Name -eq 'exit') { break }
        try {
            $operation = $cases[$request.Name]
            if ($null -eq $operation) { throw "Unknown scenario: $($request.Name)" }
            if ($request.Verify) {
                $items = @(& $operation)
                $normalized = @(foreach ($item in $items) {
                    if ($item -is [FastFs.PowerShell.FastFsEntry]) {
                        # touch intentionally changes Modified on each call.
                        [ordered]@{ Path = $item.Path; Name = $item.Name; Kind = $item.Kind; Length = $item.Length; IsReadOnly = $item.IsReadOnly }
                    } else {
                        [ordered]@{ Type = $item.GetType().FullName; Text = [string]$item }
                    }
                })
                if ($request.Name -like 'rg-*') { $normalized = @($normalized | Sort-Object { $_.Text }) }
                $json = ConvertTo-Json -InputObject $normalized -Depth 4 -Compress
                $digest = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes($json)))
                [Console]::Out.WriteLine((@{ Count = $items.Count; Digest = $digest } | ConvertTo-Json -Compress))
                continue
            }
            $watch = [Diagnostics.Stopwatch]::StartNew()
            for ($i = 0; $i -lt $request.Repetitions; $i++) { & $operation | Out-Null }
            $watch.Stop()
            $response = @{ Milliseconds = $watch.Elapsed.TotalMilliseconds / $request.Repetitions }
        } catch {
            $response = @{ Error = $_.ToString() }
        }
        [Console]::Out.WriteLine(($response | ConvertTo-Json -Compress))
    }
    return
}
$results = foreach ($name in $cases.Keys) {
    if ($name -notlike $Scenario) { continue }
    $operation = $cases[$name]
    for ($i = 0; $i -lt 5; $i++) { & $operation | Out-Null }
    $times = [Collections.Generic.List[double]]::new()
    for ($i = 0; $i -lt $Samples; $i++) {
        $watch = [Diagnostics.Stopwatch]::StartNew()
        & $operation | Out-Null
        $watch.Stop()
        $times.Add($watch.Elapsed.TotalMilliseconds)
    }
    $sorted = @($times | Sort-Object)
    $result = [pscustomobject]@{
        Scenario = $name
        MedianMs = $sorted[[int][Math]::Floor($sorted.Count / 2)]
        MinMs = $sorted[0]
        SamplesMs = @($times)
    }
    Write-Host ('{0,-22} {1,10:F3} ms' -f $name, $result.MedianMs)
    $result
}
[pscustomobject]@{
    Module = (Resolve-Path -LiteralPath $ModulePath).Path
    PowerShell = $PSVersionTable.PSVersion.ToString()
    Reference = [bool]$Reference
    Measurements = @($results)
} | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $OutputPath -Encoding utf8NoBOM
