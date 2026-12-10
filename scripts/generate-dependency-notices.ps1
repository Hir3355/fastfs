[CmdletBinding()]
param([Parameter(Mandatory)][string]$OutputPath)
$ErrorActionPreference = 'Stop'
$metadata = & cargo metadata --locked --offline --format-version 1 | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw 'Cannot resolve dependency licenses' }
$packages = @{}
$nodes = @{}
foreach ($package in $metadata.packages) { $packages[$package.id] = $package }
foreach ($node in $metadata.resolve.nodes) { $nodes[$node.id] = $node }
$root = @($metadata.packages | Where-Object name -eq fastfs)[0].id
$queue = [Collections.Generic.Queue[string]]::new()
$seen = [Collections.Generic.HashSet[string]]::new()
$queue.Enqueue($root)
while ($queue.Count) {
    $id = $queue.Dequeue()
    if (-not $seen.Add($id)) { continue }
    foreach ($dependency in $nodes[$id].deps) {
        if (@($dependency.dep_kinds | Where-Object { $null -eq $_.kind }).Count) {
            $queue.Enqueue($dependency.pkg)
        }
    }
}
$text = [Text.StringBuilder]::new()
$null = $text.AppendLine('FastFs runtime dependency notices (generated from Cargo.lock)')
$null = $text.AppendLine('Build-only packages are excluded. MIT is selected where dual licensing permits it.')
$null = $text.AppendLine('Bundled native-library notices are included below; command-line tools in upstream packages are not distributed.')
foreach ($id in ($seen | Where-Object { $_ -ne $root } | Sort-Object)) {
    $package = $packages[$id]
    $directory = Split-Path -Parent $package.manifest_path
    $null = $text.AppendLine("`n=== $($package.name) $($package.version) ($($package.license)) ===")
    $files = @('LICENSE-MIT', 'LICENSE.MIT', 'LICENSE.BSD-3-Clause', 'LICENSE', 'LICENSE.txt', 'LICENSE.md', 'COPYING', 'COPYRIGHT')
    if (-not (Test-Path -LiteralPath (Join-Path $directory 'LICENSE-MIT'))) { $files += 'LICENSE-APACHE' }
    $files += 'LICENSE-WHATWG'
    $included = [Collections.Generic.HashSet[string]]::new()
    foreach ($file in $files) {
        $path = Join-Path $directory $file
        if (Test-Path -LiteralPath $path -PathType Leaf) {
            $content = [IO.File]::ReadAllText($path)
            if ($included.Add($content)) { $null = $text.AppendLine($content) }
        }
    }
    if ($package.name -eq 'zstd-sys') {
        $null = $text.AppendLine([IO.File]::ReadAllText((Join-Path $directory 'zstd\LICENSE')))
    }
    if ($package.name -eq 'alloc-stdlib') {
        # The alloc-stdlib crate omits the shared repository's BSD license;
        # its sibling alloc-no-stdlib dependency includes that exact notice.
        $sibling = @($metadata.packages | Where-Object name -eq 'alloc-no-stdlib')[0]
        $null = $text.AppendLine([IO.File]::ReadAllText((Join-Path (Split-Path -Parent $sibling.manifest_path) 'LICENSE')))
    }
    if ($package.name -eq 'lzma-sys') {
        $null = $text.AppendLine('Bundled liblzma is in the public domain. XZ command-line utilities and build-system scripts are not shipped.')
        $null = $text.AppendLine([IO.File]::ReadAllText((Join-Path $directory 'xz-5.2\COPYING')))
    }
    if ($package.name -eq 'pcre2-sys') {
        # Preserve the license headers supplied with bundled PCRE2 and SLJIT,
        # including architecture-specific copyright notices. No code is copied.
        foreach ($source in [IO.Directory]::EnumerateFiles((Join-Path $directory 'upstream'), '*', [IO.SearchOption]::AllDirectories)) {
            if ([IO.Path]::GetExtension($source) -notin @('.c','.h')) { continue }
            $content = [IO.File]::ReadAllText($source)
            foreach ($header in [regex]::Matches($content, '(?s)/\*.*?\*/')) {
                if ($header.Value -match 'Redistribution and use|Permission is hereby granted|Unicode.*License') {
                    if ($included.Add($header.Value)) { $null = $text.AppendLine($header.Value) }
                }
            }
        }
    }
}
[IO.File]::WriteAllText([IO.Path]::GetFullPath($OutputPath), $text.ToString(), [Text.UTF8Encoding]::new($false))
Write-Output "Dependency notices generated: $OutputPath"
