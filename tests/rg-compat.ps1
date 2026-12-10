[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot
Import-Module (Join-Path $projectRoot 'dist\FastFs\FastFs.psd1') -Force
$fixture = [IO.Path]::GetFullPath((Join-Path $projectRoot 'target\rg-compat'))
$targetRoot = [IO.Path]::GetFullPath((Join-Path $projectRoot 'target'))
if (-not $fixture.StartsWith($targetRoot + [IO.Path]::DirectorySeparatorChar)) { throw 'Invalid fixture path' }
if (Test-Path -LiteralPath $fixture) { Remove-Item -LiteralPath $fixture -Recurse }
[IO.Directory]::CreateDirectory($fixture) | Out-Null
$path = Join-Path $fixture 'sample.txt'
[IO.File]::WriteAllText($path, "before`nfoo 12 foo`nbetween`nbar 34`nafter`n", [Text.UTF8Encoding]::new($false))

function Assert-Strings($actual, [string[]]$expected, $name) {
    if (-not [Linq.Enumerable]::SequenceEqual([string[]]@($actual), $expected)) {
        throw "$name failed: actual=$(@($actual) -join ' / '); expected=$($expected -join ' / ')"
    }
}
Assert-Strings @(fastfs rg -A 1 foo $path) @('foo 12 foo','between') '-A'
Assert-Strings @(fastfs rg -C 1 foo $path) @('before','foo 12 foo','between') '-C'
Assert-Strings @(fastfs rg -c foo $path) @('1') '-c'
Assert-Strings @(fastfs rg -l foo $path) @($path) '-l'
Assert-Strings @(@("foo`0data") | fastfs rg -a foo) @("foo`0data") '-a'
Assert-Strings @(fastfs rg -v foo $path) @('before','between','bar 34','after') '-v'
Assert-Strings @(fastfs rg -o foo $path) @('foo','foo') '-o'
Assert-Strings @(fastfs rg --count-matches foo $path) @('2') '--count-matches'
Assert-Strings @(fastfs rg -co foo $path) @('2') 'cluster -co'
Assert-Strings @(fastfs rg -n -e foo -e bar $path) @('2:foo 12 foo','4:bar 34') 'multiple -e'
Assert-Strings @(fastfs rg --replace 'N=$1' '(\d+)' $path) @('foo N=12 foo','bar N=34') '--replace'
Assert-Strings @(fastfs rg -or '$1' '(\d+)' $path) @('12','34') '-or'
Assert-Strings @(@('foofoo','foobar') | fastfs rg -P '(foo)\1') @('foofoo') 'PCRE2 backreference'
Assert-Strings @(@('foobar','foobaz') | fastfs rg -P -o 'foo(?=bar)') @('foo') 'PCRE2 lookahead'
Assert-Strings @(@('foobar') | fastfs rg -P -r '${word}!' '(?<word>foo)(?=bar)') @('foo!bar') 'PCRE2 named replacement'
Assert-Strings @("first`nsecond" | fastfs rg -U -o 'first\nsecond') @("first`nsecond") 'multiline'
Assert-Strings @("first`nsecond" | fastfs rg -U --multiline-dotall -o 'first.*second') @("first`nsecond") 'multiline dotall'
Assert-Strings @(@('foo','bar') | fastfs rg -e '-none' -e bar) @('bar') 'dash-leading -e'
Assert-Strings @(@('foo','bar') | fastfs rg -o foo -) @('foo') 'explicit stdin'
Assert-Strings @(@('foo','bar') | fastfs rg -f - $path) @('foo 12 foo','bar 34') 'pattern file stdin'
Assert-Strings @(@('foo') | fastfs rg -o '\Afoo') @('foo') 'file start anchor'
Assert-Strings @(@('foo','foo') | fastfs rg -o '\Afoo') @('foo') 'file start anchor across records'
Assert-Strings @(@('foo','foo') | fastfs rg -o 'foo\z') @() 'file end anchor with terminated records'
Assert-Strings @(@('-ErrorVariable foo') | fastfs rg -F -o -e '-ErrorVariable') @('-ErrorVariable') 'common-parameter text pattern'

$patternsPath = Join-Path $fixture 'patterns.txt'
[IO.File]::WriteAllText($patternsPath, "foo`nbar`n")
Assert-Strings @(fastfs rg -f $patternsPath $path) @('foo 12 foo','bar 34') '-f'
$emptyPatterns = Join-Path $fixture 'empty-patterns.txt'
[IO.File]::WriteAllText($emptyPatterns, '')
Assert-Strings @(fastfs rg -f $emptyPatterns $path) @() 'empty pattern file'

$rust = Join-Path $fixture 'code.rs'
$python = Join-Path $fixture 'code.py'
[IO.File]::WriteAllText($rust, "foo rust`n")
[IO.File]::WriteAllText($python, "foo python`n")
$typed = @(fastfs rg -t rust foo $fixture)
if ($typed.Count -ne 1 -or $typed[0] -notlike '*code.rs:foo rust') { throw '-t failed' }
$notTyped = @(fastfs rg -T rust -g 'code.*' foo $fixture)
if ($notTyped.Count -ne 1 -or $notTyped[0] -notlike '*code.py:foo python') { throw '-T failed' }
Assert-Strings @(fastfs rg --files -t rust $fixture) @($rust) '--files'
Assert-Strings @(fastfs rg --files --type-add 'custom:*.rs' -t custom $fixture) @($rust) '--type-add'
if (@(fastfs rg --type-list).Count -lt 30) { throw '--type-list failed' }
Assert-Strings @(fastfs rg --files-without-match absent $path) @($path) '--files-without-match'
Assert-Strings @(fastfs rg --files-without-match foo $path) @() '--files-without-match with matches'
Assert-Strings @(fastfs rg -q foo $path) @() '-q'
if ($LASTEXITCODE -ne 0) { throw 'quiet match exit code failed' }
$null = @(fastfs rg -q missing $path)
if ($LASTEXITCODE -ne 1) { throw 'quiet nonmatch exit code failed' }
$e = @()
$null = @(fastfs rg -q '(' $path -ErrorAction SilentlyContinue -ErrorVariable +e)
if ($LASTEXITCODE -ne 2 -or $e.Count -ne 1) { throw 'quiet error exit code failed' }

$jsonLines = @(fastfs rg --json 'foo' $path | ConvertFrom-Json)
$jsonMatch = @($jsonLines | Where-Object type -eq match)
if ($jsonMatch.Count -ne 1 -or $jsonMatch[0].data.submatches.Count -ne 2 -or
    $jsonMatch[0].data.line_number -ne 2 -or $jsonMatch[0].data.absolute_offset -ne 7 -or
    $jsonLines[0].type -ne 'begin' -or $jsonLines[-1].type -ne 'summary') { throw '--json failed' }
$stdinJson = @(@('foo','bar') | fastfs rg --json foo | ConvertFrom-Json)
if ($stdinJson[-1].type -ne 'summary' -or $stdinJson[-1].data.stats.matches -ne 1) { throw 'stdin JSON summary failed' }

$shiftJis = Join-Path $fixture 'shift-jis.txt'
[Text.Encoding]::RegisterProvider([Text.CodePagesEncodingProvider]::Instance)
[IO.File]::WriteAllBytes($shiftJis, [Text.Encoding]::GetEncoding(932).GetBytes("日本語 foo`r`n"))
Assert-Strings @(fastfs rg -E shift_jis '日本語' $shiftJis) @('日本語 foo') 'Shift-JIS'
$utf16 = Join-Path $fixture 'utf16.txt'
[IO.File]::WriteAllText($utf16, "日本語 foo`r`n", [Text.Encoding]::Unicode)
Assert-Strings @(fastfs rg -o '日本語' $utf16) @('日本語') 'UTF-16 advanced mode'

# Generate binary test data with Python's standard-library codecs. Source
# fixture: sample.txt; outputs: sample.gz, sample.xz and sample.bz2.
$generator = "import pathlib,gzip,lzma,bz2,sys; p=pathlib.Path(sys.argv[1]); data=p.read_bytes(); [(p.with_suffix(ext).write_bytes(codec.compress(data))) for ext,codec in [('.gz',gzip),('.xz',lzma),('.bz2',bz2)]]"
& python -c $generator $path
if ($LASTEXITCODE -ne 0) { throw 'Compressed fixture generation failed' }
foreach ($extension in @('.gz','.xz','.bz2')) {
    $compressed = [IO.Path]::ChangeExtension($path, $extension)
    Assert-Strings @(fastfs rg -n foo $compressed) @('2:foo 12 foo') "automatic $extension"
    Assert-Strings @(fastfs rg -z -o foo $compressed) @('foo','foo') "-z $extension"
}

function Test-ErrorScope {
    fastfs sed -n '20,10p' $path -ErrorAction SilentlyContinue -ErrorVariable createdError
    if ($createdError.Count -ne 1) { throw 'ErrorVariable creation scope failed' }
    fastfs sed -n '20,10p' $path -ErrorAction SilentlyContinue -ErrorVariable +createdError
    if ($createdError.Count -ne 2) { throw 'ErrorVariable append scope failed' }
    fastfs sed -n '20,10p' $path -ErrorAction SilentlyContinue -ErrorVariable createdError
    if ($createdError.Count -ne 1) { throw 'ErrorVariable reset scope failed' }
}
Test-ErrorScope
foreach ($extension in @('gz','xz','bz2','lz4','lzma','br','zst')) {
    $compressed = Join-Path $projectRoot "target\compression-fixtures\sample.$extension"
    Assert-Strings @(fastfs rg -n foo $compressed) @('2:foo 12 foo') "native $extension"
    Assert-Strings @(fastfs rg -z -o foo $compressed) @('foo','foo') "extended $extension"
}
Write-Output 'FastFs rg compatibility tests passed'
