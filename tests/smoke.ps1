[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot
$moduleManifest = Join-Path $projectRoot 'dist\FastFs\FastFs.psd1'
$thirdPartyNotices = Join-Path $projectRoot 'dist\FastFs\THIRD_PARTY_NOTICES.md'
$rustStdCopyright = Join-Path $projectRoot 'dist\FastFs\RUST-STDLIB-COPYRIGHT.html'
$targetRoot = [IO.Path]::GetFullPath((Join-Path $projectRoot 'target'))
$fixtureRoot = [IO.Path]::GetFullPath((Join-Path $targetRoot 'smoke-fixture'))

foreach ($noticePath in @($thirdPartyNotices, $rustStdCopyright)) {
    if (-not (Test-Path -LiteralPath $noticePath -PathType Leaf)) {
        throw "配布用のライセンス通知が見つかりません: $noticePath"
    }
}
$thirdPartyText = [IO.File]::ReadAllText($thirdPartyNotices)
if (-not $thirdPartyText.Contains('UNICODE, INC. LICENSE AGREEMENT - DATA FILES AND SOFTWARE')) {
    throw 'Unicodeライセンスが第三者通知に含まれていません'
}

if (-not $fixtureRoot.StartsWith(
    $targetRoot + [IO.Path]::DirectorySeparatorChar,
    [StringComparison]::OrdinalIgnoreCase)) {
    throw "テスト用ディレクトリが target の外側です: $fixtureRoot"
}
if (Test-Path -LiteralPath $fixtureRoot) {
    Remove-Item -LiteralPath $fixtureRoot -Recurse
}

New-Item -ItemType Directory -Path $fixtureRoot -Force | Out-Null
Set-Content -LiteralPath (Join-Path $fixtureRoot 'one.txt') -Value @('alpha', 'beta') -Encoding utf8NoBOM
Set-Content -LiteralPath (Join-Path $fixtureRoot 'two.log') -Value 'log' -Encoding utf8NoBOM

Import-Module $moduleManifest -Force

$expectedVersion = (Import-PowerShellDataFile -LiteralPath $moduleManifest).ModuleVersion
$cliVersion = & (Join-Path $projectRoot 'dist\FastFs\fastfs.exe') --version
$assemblyVersion = [FastFs.PowerShell.InvokeFastFsCommand].Assembly.GetName().Version.ToString(3)
if ($LASTEXITCODE -ne 0 -or $cliVersion -cne "fastfs $expectedVersion" -or
    (fastfs --version) -cne $cliVersion -or $assemblyVersion -cne $expectedVersion) {
    throw 'CLI、Rust DLL、PowerShell モジュールのバージョンが一致しません'
}

$listing = @(fastfs ls $fixtureRoot)
if ($listing.Count -ne 2 -or $listing[0].GetType().FullName -ne 'FastFs.PowerShell.FastFsEntry') {
    throw 'ls の結果が不正です'
}

$found = @(fastfs find $fixtureRoot -name '*.txt')
if ($found.Count -ne 1 -or $found[0].Name -ne 'one.txt') {
    throw 'find の結果が不正です'
}

$touchedPath = Join-Path $fixtureRoot 'new.txt'
$null = fastfs touch $touchedPath
if (-not (Test-Path -LiteralPath $touchedPath)) {
    throw 'touch がファイルを作成しませんでした'
}

$content = @(fastfs cat (Join-Path $fixtureRoot 'one.txt'))
if ($content.Count -ne 2 -or $content[0] -ne 'alpha' -or $content[1] -ne 'beta') {
    throw 'cat の結果が不正です'
}

$rangePath = Join-Path $fixtureRoot 'range.txt'
$rangeLines = [string[]](1..30 | ForEach-Object { "line-$($_.ToString('D2'))" })
[IO.File]::WriteAllLines($rangePath, $rangeLines, [Text.UTF8Encoding]::new($false))
$expectedRange = [string[]]$rangeLines[9..19]
$rangeWithN = [string[]]@(fastfs sed -n '10,20p' $rangePath)
$rangeWithoutN = [string[]]@(fastfs sed '10,20p' $rangePath)
if (-not [Linq.Enumerable]::SequenceEqual($rangeWithN, $expectedRange) -or
    -not [Linq.Enumerable]::SequenceEqual($rangeWithoutN, $expectedRange)) {
    throw 'sed の範囲表示または -n の省略動作が不正です'
}

$singleLine = [string[]]@(fastfs sed -n '10p' $rangePath)
$openRange = [string[]]@($rangePath | fastfs sed -n '25,$p')
if ($singleLine.Count -ne 1 -or $singleLine[0] -ne 'line-10' -or
    $openRange.Count -ne 6 -or $openRange[0] -ne 'line-25' -or
    $openRange[-1] -ne 'line-30') {
    throw 'sed の単一行表示、終端省略、またはパイプライン入力が不正です'
}

$lfWithoutFinalNewlinePath = Join-Path $fixtureRoot 'lf-no-final-newline.txt'
[IO.File]::WriteAllText(
    $lfWithoutFinalNewlinePath,
    "先頭`n中央`n終端",
    [Text.UTF8Encoding]::new($false))
$lfRange = [string[]]@(fastfs sed -n '2,$p' $lfWithoutFinalNewlinePath)
if ($lfRange.Count -ne 2 -or $lfRange[0] -ne '中央' -or $lfRange[1] -ne '終端') {
    throw 'sed のLF、Unicode、または終端改行なしの処理が不正です'
}

$invalidSedErrors = @()
$invalidSedOutput = @(fastfs sed -n '20,10p' $rangePath `
    -ErrorAction SilentlyContinue -ErrorVariable +invalidSedErrors)
if ($invalidSedOutput.Count -ne 0 -or $invalidSedErrors.Count -ne 1 -or
    $invalidSedErrors[0].FullyQualifiedErrorId -notlike 'FastFs.InvalidScript*') {
    throw 'sed の不正な範囲が ErrorRecord へ正しく変換されませんでした'
}

$searchRoot = Join-Path $fixtureRoot 'search'
[IO.Directory]::CreateDirectory($searchRoot) | Out-Null
$searchPath = Join-Path $searchRoot 'sample.txt'
[IO.File]::WriteAllLines(
    $searchPath,
    [string[]]@('before', 'Needle one', 'between', 'Needle two', 'after'),
    [Text.UTF8Encoding]::new($false))
[IO.File]::WriteAllText(
    (Join-Path $searchRoot 'other.log'),
    "Needle log`n",
    [Text.UTF8Encoding]::new($false))
[IO.File]::WriteAllText(
    (Join-Path $searchRoot '.hidden.txt'),
    "Needle hidden`n",
    [Text.UTF8Encoding]::new($false))
[IO.File]::WriteAllText(
    (Join-Path $searchRoot '.ignore'),
    "ignored.txt`n",
    [Text.UTF8Encoding]::new($false))
[IO.File]::WriteAllText(
    (Join-Path $searchRoot 'ignored.txt'),
    "Needle ignored`n",
    [Text.UTF8Encoding]::new($false))
[IO.File]::WriteAllText(
    (Join-Path $searchRoot '.rgignore'),
    "rgignored.txt`n",
    [Text.UTF8Encoding]::new($false))
[IO.File]::WriteAllText(
    (Join-Path $searchRoot 'rgignored.txt'),
    "Needle rgignored`n",
    [Text.UTF8Encoding]::new($false))

$searchMatches = [string[]]@(fastfs rg -n -C 1 'Needle' $searchPath)
$expectedSearchMatches = [string[]]@(
    '1-before',
    '2:Needle one',
    '3-between',
    '4:Needle two',
    '5-after'
)
if (-not [Linq.Enumerable]::SequenceEqual($searchMatches, $expectedSearchMatches)) {
    throw 'rg の行番号または前後文脈が不正です'
}

$lineBoundaryMatches = [string[]]@(fastfs rg -n '^Needle one\r?$' $searchPath)
if ($lineBoundaryMatches.Count -ne 1 -or $lineBoundaryMatches[0] -ne '2:Needle one') {
    throw 'rg の行境界matcher設定が不正です'
}

$crlfExactPath = Join-Path $searchRoot 'crlf-exact.txt'
[IO.File]::WriteAllText(
    $crlfExactPath,
    "exact-line`r`nexact-line-suffix`r`n",
    [Text.UTF8Encoding]::new($false))
$crlfExactMatches = [string[]]@(fastfs rg -n -LineRegexp 'exact-line' $crlfExactPath)
if ($crlfExactMatches.Count -ne 1 -or $crlfExactMatches[0] -ne '1:exact-line') {
    throw 'rg のCRLFに対する行全体一致が不正です'
}

$literalRegexPath = Join-Path $fixtureRoot 'literal-regex.txt'
[IO.File]::WriteAllText(
    $literalRegexPath,
    "literal.value`nliteralXvalue`nliteralZvalue`n",
    [Text.UTF8Encoding]::new($false))
$regexMetacharMatches = [string[]]@(fastfs rg -n 'literal.value' $literalRegexPath)
$fixedLiteralMatches = [string[]]@(fastfs rg -n -FixedStrings 'literal.value' $literalRegexPath)
$automataRegexMatches = [string[]]@(fastfs rg -n '^literal(?:\.|[X])value$' $literalRegexPath)
if (-not [Linq.Enumerable]::SequenceEqual(
        $regexMetacharMatches,
        [string[]]@('1:literal.value', '2:literalXvalue', '3:literalZvalue')) -or
    -not [Linq.Enumerable]::SequenceEqual($fixedLiteralMatches, [string[]]@('1:literal.value')) -or
    -not [Linq.Enumerable]::SequenceEqual(
        $automataRegexMatches,
        [string[]]@('1:literal.value', '2:literalXvalue'))) {
    throw 'rg の固定文字列、正規表現、またはregex-automata経路が不正です'
}

$utf16Cases = @(
    [PSCustomObject]@{
        Label = 'UTF-16 LE'
        Path = Join-Path $fixtureRoot 'utf16-le.txt'
        Encoding = [Text.UnicodeEncoding]::new($false, $true)
    },
    [PSCustomObject]@{
        Label = 'UTF-16 BE'
        Path = Join-Path $fixtureRoot 'utf16-be.txt'
        Encoding = [Text.UnicodeEncoding]::new($true, $true)
    }
)
foreach ($utf16Case in $utf16Cases) {
    [IO.File]::WriteAllText($utf16Case.Path, "first`nneedle", $utf16Case.Encoding)
    $atStart = [string[]]@(fastfs rg -n '\Afirst' $utf16Case.Path)
    $notAtStart = [string[]]@(fastfs rg -n '\Aneedle' $utf16Case.Path)
    $atEnd = [string[]]@(fastfs rg -n 'needle\z' $utf16Case.Path)
    $notAtEnd = [string[]]@(fastfs rg -n 'first\z' $utf16Case.Path)
    if ($atStart.Count -ne 1 -or $atStart[0] -ne '1:first' -or
        $notAtStart.Count -ne 0 -or
        $atEnd.Count -ne 1 -or $atEnd[0] -ne '2:needle' -or
        $notAtEnd.Count -ne 0) {
        throw "rg の$($utf16Case.Label)に対する \A / \z アンカー処理が不正です"
    }
}

$globMatches = [string[]]@(fastfs rg -n -g '*.txt' 'Needle' $searchRoot)
if ($globMatches.Count -ne 5 -or
    @($globMatches | Where-Object { $_ -match 'sample\.txt:2:Needle one$' }).Count -ne 1 -or
    @($globMatches | Where-Object { $_ -match 'sample\.txt:4:Needle two$' }).Count -ne 1 -or
    @($globMatches | Where-Object { $_ -match '\.hidden\.txt:1:Needle hidden$' }).Count -ne 1 -or
    @($globMatches | Where-Object { $_ -match 'ignored\.txt:1:Needle ignored$' }).Count -ne 1 -or
    @($globMatches | Where-Object { $_ -match 'rgignored\.txt:1:Needle rgignored$' }).Count -ne 1) {
    throw 'rg の再帰走査またはglobが不正です'
}

[IO.File]::WriteAllText(
    (Join-Path $searchRoot 'brace.rs'),
    "Brace token rust`n",
    [Text.UTF8Encoding]::new($false))
[IO.File]::WriteAllText(
    (Join-Path $searchRoot 'brace.ts'),
    "Brace token typescript`n",
    [Text.UTF8Encoding]::new($false))
[IO.File]::WriteAllText(
    (Join-Path $searchRoot 'brace.js'),
    "Brace token javascript`n",
    [Text.UTF8Encoding]::new($false))
$braceGlobMatches = [string[]]@(fastfs rg -n -Glob '*.{rs,ts}' 'Brace token' $searchRoot)
if ($braceGlobMatches.Count -ne 2 -or
    @($braceGlobMatches | Where-Object { $_ -match 'brace\.rs:1:Brace token rust$' }).Count -ne 1 -or
    @($braceGlobMatches | Where-Object { $_ -match 'brace\.ts:1:Brace token typescript$' }).Count -ne 1) {
    throw 'rg のbrace glob展開または-Globパラメーターが不正です'
}

$defaultSearchMatches = [string[]]@(fastfs rg -n 'Needle' $searchRoot)
if ($defaultSearchMatches.Count -ne 3 -or
    @($defaultSearchMatches | Where-Object { $_ -match '\.hidden\.txt' }).Count -ne 0 -or
    @($defaultSearchMatches | Where-Object { $_ -match 'ignored\.txt' }).Count -ne 0 -or
    @($defaultSearchMatches | Where-Object { $_ -match 'rgignored\.txt' }).Count -ne 0) {
    throw 'rg の標準的な隠しファイル除外が不正です'
}

$noIgnoreMatches = [string[]]@(fastfs rg -n -NoIgnore 'Needle' $searchRoot)
if (@($noIgnoreMatches | Where-Object { $_ -match 'ignored\.txt:1:Needle ignored$' }).Count -ne 1 -or
    @($noIgnoreMatches | Where-Object { $_ -match 'rgignored\.txt:1:Needle rgignored$' }).Count -ne 1 -or
    @($noIgnoreMatches | Where-Object { $_ -match '\.hidden\.txt' }).Count -ne 0) {
    throw 'rg の.rgignoreまたは-NoIgnoreが不正です'
}

$pipelineMatches = [string[]]@(fastfs ls $searchPath | fastfs rg -n -F 'Needle')
if ($pipelineMatches.Count -ne 2 -or $pipelineMatches[0] -ne '2:Needle one') {
    throw 'rg の固定文字列またはパイプライン入力が不正です'
}

$dashPatternPath = Join-Path $searchRoot 'dash.txt'
[IO.File]::WriteAllText(
    $dashPatternPath,
    "-leading-dash`n",
    [Text.UTF8Encoding]::new($false))
$dashPatternMatches = [string[]]@(fastfs rg -n -e '-leading-dash' $dashPatternPath)
$namedDashPatternMatches = [string[]]@(fastfs rg -n -Pattern '-leading-dash' $dashPatternPath)
if ($dashPatternMatches.Count -ne 1 -or $dashPatternMatches[0] -ne '1:-leading-dash' -or
    $namedDashPatternMatches.Count -ne 1 -or $namedDashPatternMatches[0] -ne '1:-leading-dash') {
    throw 'rg の-eまたは-Patternによるハイフン始まりパターンが不正です'
}

$cliCompatPath = Join-Path $fixtureRoot 'rg-cli-compat.txt'
[IO.File]::WriteAllText(
    $cliCompatPath,
    "Needle`nneedle`nneedles`n",
    [Text.UTF8Encoding]::new($false))
$smartCaseMatches = [string[]]@(fastfs rg -n -SmartCase -WordRegexp 'needle' $cliCompatPath)
$smartCaseUpperMatches = [string[]]@(fastfs rg -n -SmartCase -WordRegexp 'Needle' $cliCompatPath)
$maxCountMatches = [string[]]@(fastfs rg -n -MaxCount 1 'needle' $cliCompatPath)
$filesWithMatches = [string[]]@(fastfs rg -FilesWithMatches -WordRegexp 'needle' $cliCompatPath)
$countMatches = [string[]]@(fastfs rg -Count -SmartCase -WordRegexp 'needle' $cliCompatPath)
if (-not [Linq.Enumerable]::SequenceEqual($smartCaseMatches, [string[]]@('1:Needle', '2:needle')) -or
    -not [Linq.Enumerable]::SequenceEqual($smartCaseUpperMatches, [string[]]@('1:Needle')) -or
    -not [Linq.Enumerable]::SequenceEqual($maxCountMatches, [string[]]@('2:needle')) -or
    -not [Linq.Enumerable]::SequenceEqual($filesWithMatches, [string[]]@($cliCompatPath)) -or
    -not [Linq.Enumerable]::SequenceEqual($countMatches, [string[]]@('2'))) {
    throw 'rg の既存CLIオプション互換性が不正です'
}

$searchErrors = @()
$invalidSearch = @(fastfs rg '(' $searchPath `
    -ErrorAction SilentlyContinue -ErrorVariable +searchErrors)
if ($invalidSearch.Count -ne 0 -or $searchErrors.Count -ne 1 -or
    $searchErrors[0].FullyQualifiedErrorId -notlike 'FastFs.InvalidPattern*') {
    throw 'rg の不正な正規表現が ErrorRecord へ正しく変換されませんでした'
}

$prefix = fastfs cat (Join-Path $fixtureRoot 'one.txt') | head -c 7
if ($prefix -ne "alpha$([Environment]::NewLine)b") {
    throw "head -c の結果が不正です: '$prefix'"
}

$unicodePrefix = '日😀本語' | head -c 3
if ($unicodePrefix -ne '日😀本') {
    throw "head -c の文字数処理が不正です: '$unicodePrefix'"
}

$crlfPrefix = "a`r`nb" | head -c 2
if ($crlfPrefix -ne "a`r`n") {
    throw "head -c が CRLF を途中で分割しました: '$crlfPrefix'"
}

$combiningInput = "e$([char]0x0301)x"
$combiningPrefix = $combiningInput | head -c 1
if ($combiningPrefix -ne $combiningInput.Substring(0, 2)) {
    throw "head -c が結合文字を途中で分割しました: '$combiningPrefix'"
}

$joinedEmojiInput = "👩‍💻x"
$joinedEmojiElements = [Globalization.StringInfo]::GetTextElementEnumerator($joinedEmojiInput)
$null = $joinedEmojiElements.MoveNext()
$joinedEmojiPrefix = $joinedEmojiInput | head -c 1
if ($joinedEmojiPrefix -ne $joinedEmojiElements.GetTextElement()) {
    throw "head -c が結合絵文字を途中で分割しました: '$joinedEmojiPrefix'"
}

$batchTextPath = Join-Path $fixtureRoot 'batch-lines.txt'
$batchLines = @(0..1024 | ForEach-Object { "line-$($_.ToString('D4'))" })
Set-Content -LiteralPath $batchTextPath -Value $batchLines -Encoding utf8NoBOM
$batchContent = @(fastfs cat $batchTextPath)
if ($batchContent.Count -ne 1025 -or
    $batchContent[0] -ne 'line-0000' -or
    $batchContent[1024] -ne 'line-1024') {
    throw 'cat のテキストバッチ境界処理が不正です'
}

$batchEntryRoot = Join-Path $fixtureRoot 'batch-entries'
[IO.Directory]::CreateDirectory($batchEntryRoot) | Out-Null
0..256 | ForEach-Object {
    [IO.File]::WriteAllText(
        (Join-Path $batchEntryRoot "entry-$($_.ToString('D4')).txt"),
        '')
}
$batchEntries = @(fastfs ls $batchEntryRoot)
if ($batchEntries.Count -ne 257 -or
    $batchEntries[0].Name -ne 'entry-0000.txt' -or
    $batchEntries[256].Name -ne 'entry-0256.txt') {
    throw 'ls のエントリバッチ境界処理が不正です'
}

$streamRoot = Join-Path $fixtureRoot 'stream-search'
[IO.Directory]::CreateDirectory($streamRoot) | Out-Null
$streamPath = Join-Path $streamRoot 'many.txt'
[IO.File]::WriteAllLines(
    $streamPath,
    [string[]]@(0..699 | ForEach-Object { "stream-match-$($_.ToString('D4'))" }),
    [Text.UTF8Encoding]::new($false))
0..64 | ForEach-Object {
    [IO.File]::WriteAllText((Join-Path $streamRoot "filler-$($_.ToString('D2')).txt"), 'none')
}
$streamPrefix = fastfs rg -n 'stream-match' $streamRoot | head -c 120
if ($streamPrefix.Length -lt 100 -or $streamPrefix -notmatch 'stream-match-0000') {
    throw 'rg のチャンク送信またはhead早期停止が不正です'
}

$streamFirstLines = [string[]]@(fastfs rg -n 'stream-match' $streamRoot | head -n 2)
$streamAfterHead = [string[]]@(fastfs rg -n -MaxCount 1 'stream-match' $streamPath)
if (-not [Linq.Enumerable]::SequenceEqual(
        $streamFirstLines,
        [string[]]@(
            "$streamPath`:1:stream-match-0000",
            "$streamPath`:2:stream-match-0001")) -or
    -not [Linq.Enumerable]::SequenceEqual($streamAfterHead, [string[]]@('1:stream-match-0000'))) {
    throw 'rg のhead停止後の出力または停止状態の復帰が不正です'
}

$cacheRoot = Join-Path $fixtureRoot 'cache-search'
[IO.Directory]::CreateDirectory($cacheRoot) | Out-Null
0..1023 | ForEach-Object {
    [IO.File]::WriteAllText(
        (Join-Path $cacheRoot "cached-$($_.ToString('D4')).txt"),
        'stable')
}
$null = fastfs rg -Count 'cache-new-match' $cacheRoot
$newCachePath = Join-Path $cacheRoot 'new-match.txt'
[IO.File]::WriteAllText($newCachePath, 'cache-new-match')
$cacheMatches = @()
for ($attempt = 0; $attempt -lt 100; $attempt++) {
    $cacheMatches = [string[]]@(fastfs rg -n 'cache-new-match' $cacheRoot)
    if ($cacheMatches.Count -eq 1) {
        break
    }
    [Threading.Thread]::Sleep(20)
}
if ($cacheMatches.Count -ne 1 -or $cacheMatches[0] -notmatch 'new-match\.txt:1:cache-new-match$') {
    throw 'rg の変更監視付きファイル一覧キャッシュが失効しませんでした'
}

$innerCounts = [Collections.Generic.List[int]]::new()
$outerResult = @(1..2 | ForEach-Object {
    $innerContent = @(fastfs cat (Join-Path $fixtureRoot 'one.txt'))
    $innerCounts.Add($innerContent.Count)
    "outer-$_"
} | head -n 1)
if ($outerResult.Count -ne 1 -or
    $innerCounts.Count -ne 2 -or
    $innerCounts[0] -ne 2 -or
    $innerCounts[1] -ne 2) {
    throw '外側の head が内側の FastFs を誤って停止しました'
}

$missingPaths = [string[]](0..7 | ForEach-Object {
    Join-Path $fixtureRoot "missing-$_.txt"
})
$nativeErrors = @()
$mergedError = @(
    fastfs cat $missingPaths -ErrorAction Continue -ErrorVariable +nativeErrors 2>&1 |
        head -n 1
)
if ($mergedError.Count -ne 1 -or
    $mergedError[0] -isnot [Management.Automation.ErrorRecord] -or
    $nativeErrors.Count -ne 1) {
    throw 'ErrorRecord の変換または head によるエラー生成の早期停止が不正です'
}
$contentAfterError = @(fastfs cat (Join-Path $fixtureRoot 'one.txt'))
if ($contentAfterError.Count -ne 2) {
    throw 'head の停止状態が次の FastFs 呼び出しへ残留しました'
}

$nested = @(fastfs cat $batchTextPath | ForEach-Object {
    $inner = @(fastfs cat (Join-Path $fixtureRoot 'one.txt') | head 1)
    if ($inner.Count -ne 1 -or $inner[0] -ne 'alpha') { throw 'Nested head failed' }
    $_
} | head 1)
if ($nested.Count -ne 1 -or $nested[0] -ne 'line-0000') {
    throw 'Nested native producers did not stop at the requested limit'
}
$allAfterNested = @(fastfs cat $batchTextPath)
if ($allAfterNested.Count -ne 1025 -or $allAfterNested[0] -isnot [string]) {
    throw 'Text batching changed the output type or retained cancellation'
}
$asciiCombining = ('a' * 8000) + "e$([char]0x0301)x"
$asciiCombiningPrefix = $asciiCombining | head -c 8001
if ($asciiCombiningPrefix -cne $asciiCombining.Substring(0, 8002)) {
    throw 'ASCII prefix optimization split a combining character'
}

$zstdRoot = Join-Path $fixtureRoot 'zstd'
[IO.Directory]::CreateDirectory($zstdRoot) | Out-Null
# A valid Zstandard single-segment frame with one raw block; no external
# compressor is required for the PowerShell integration test.
$zstdText = [Text.Encoding]::UTF8.GetBytes("before`nNeedle one`nbetween`nNeedle two`nafter`n")
$blockHeader = ($zstdText.Length -shl 3) -bor 1
$zstdBytes = [byte[]]@(0x28, 0xb5, 0x2f, 0xfd, 0x20, $zstdText.Length,
    ($blockHeader -band 255), (($blockHeader -shr 8) -band 255), 0) + $zstdText
$zstdPath = Join-Path $zstdRoot 'sample.zst'
$zstdOtherPath = Join-Path $zstdRoot 'sample.data'
[IO.File]::WriteAllBytes($zstdPath, $zstdBytes)
[IO.File]::WriteAllBytes($zstdOtherPath, $zstdBytes)
[IO.File]::WriteAllText((Join-Path $zstdRoot 'plain.zst'), "Needle plain`n")
$zstdMatches = [string[]]@(fastfs rg -n -C 1 'Needle' $zstdPath)
if (-not [Linq.Enumerable]::SequenceEqual($zstdMatches, $expectedSearchMatches)) {
    throw 'rg のZstandard検索の行番号・文脈が不正です'
}
$zstdPiped = [string[]]@(fastfs ls $zstdOtherPath | fastfs rg -n 'Needle')
if ($zstdPiped.Count -ne 2 -or $zstdPiped[0] -ne '2:Needle one') {
    throw 'rg の拡張子非依存のZstandard自動判定・パイプラインが不正です'
}
$zstdCounts = @(fastfs rg -Count 'Needle' $zstdRoot)
if ($zstdCounts.Count -ne 3 -or @(fastfs rg -FilesWithMatches 'Needle' $zstdRoot).Count -ne 3) {
    throw 'rg の通常・Zstandard混在ディレクトリ検索が不正です'
}
$zstdLimit = @(fastfs rg -n -m 1 'Needle' $zstdPath)
$zstdHead = @(fastfs rg -n 'Needle' $zstdPath | head 1)
if ($zstdLimit.Count -ne 1 -or $zstdHead.Count -ne 1) {
    throw 'rg のZstandard検索の途中停止が不正です'
}
$zstdBadPath = Join-Path $zstdRoot 'broken.zst'
[IO.File]::WriteAllBytes($zstdBadPath, [byte[]]@(0x28, 0xb5, 0x2f, 0xfd, 0xff))
$zstdErrors = @()
$null = @(fastfs rg 'Needle' $zstdBadPath $zstdPath `
    -ErrorAction SilentlyContinue -ErrorVariable +zstdErrors)
if ($zstdErrors.Count -ne 1 -or $zstdErrors[0] -isnot [Management.Automation.ErrorRecord]) {
    throw 'rg のZstandard破損データが ErrorRecord へ正しく変換されませんでした'
}

$stdinRecords = [string[]]@('- [ Options ] -', '17200 first', 'unrelated', '17299 日本語')
$stdinMatches = [string[]]@($stdinRecords | fastfs rg -n '172[0-9][0-9]')
if (-not [Linq.Enumerable]::SequenceEqual($stdinMatches, [string[]]@('2:17200 first', '4:17299 日本語'))) {
    throw 'rg のテキストパイプ検索または行番号が不正です'
}
$stdinContext = [string[]]@(@('before', 'Needle one', 'between', 'Needle two', 'after') |
    fastfs rg -n -C 1 'Needle')
if (-not [Linq.Enumerable]::SequenceEqual($stdinContext, $expectedSearchMatches)) {
    throw 'rg のパイプ入力間の文脈表示が不正です'
}
if (@($stdinRecords | fastfs rg -Count '172[0-9][0-9]')[0] -ne '2' -or
    @($stdinRecords | fastfs rg -Count 'absent')[0] -ne '0' -or
    @(@() | fastfs rg -Count 'Needle')[0] -ne '0') {
    throw 'rg のテキストパイプの件数または空入力が不正です'
}
$stdinMultiline = [string[]]@("before`r`nNeedle 日本語" | fastfs rg -n 'Needle')
if ($stdinMultiline.Count -ne 1 -or $stdinMultiline[0] -ne '2:Needle 日本語') {
    throw 'rg の複数行文字列のパイプ検索が不正です'
}
$stdinEmptyLine = [string[]]@(@('', 'a', '') | fastfs rg -n '^$')
if (-not [Linq.Enumerable]::SequenceEqual($stdinEmptyLine, [string[]]@('1:', '3:'))) {
    throw 'rg の空文字列のパイプ検索が不正です'
}
$stdinLimited = @($stdinRecords | fastfs rg -m 1 '172[0-9][0-9]')
$stdinHead = @($stdinRecords | fastfs rg '172[0-9][0-9]' | head 1)
if ($stdinLimited.Count -ne 1 -or $stdinHead.Count -ne 1 -or
    @($stdinRecords | fastfs rg -FilesWithMatches '172[0-9][0-9]')[0] -ne '<stdin>') {
    throw 'rg のテキストパイプの制限またはファイル名のみ表示が不正です'
}
$explicitPathMatches = @('unrelated' | fastfs rg -n 'Needle' $searchPath)
if ($explicitPathMatches.Count -ne 2 -or @($searchPath | fastfs rg -Count 'Needle')[0] -ne '0') {
    throw 'rg の明示的パスまたは文字列のテキスト扱いが不正です'
}
$directInput = @(fastfs rg -n 'Needle' -InputObject 'Needle direct')
if ($directInput.Count -ne 1 -or $directInput[0] -ne '1:Needle direct') {
    throw 'rg の InputObject 指定が不正です'
}
$stdinErrors = @()
$null = @($stdinRecords | fastfs rg '(' -ErrorAction SilentlyContinue -ErrorVariable +stdinErrors)
if ($stdinErrors.Count -ne 1 -or $stdinErrors[0].FullyQualifiedErrorId -notlike 'FastFs.InvalidPattern*') {
    throw 'rg のパイプ検索の正規表現エラー変換が不正です'
}
$nativeScript = "Write-Output '- [ Options ] -'; Write-Output '17200 hash'"
$nativeStdin = @(& (Join-Path $PSHOME 'pwsh.exe') -NoProfile -Command $nativeScript |
    fastfs rg '172[0-9][0-9]')
if ($nativeStdin.Count -ne 1 -or $nativeStdin[0] -ne '17200 hash') {
    throw 'rg の外部プロセス出力の検索が不正です'
}
$streamingState = @{ Read = 0 }
$observedReads = [Collections.Generic.List[int]]::new()
$null = @(1..3 | ForEach-Object {
    $streamingState.Read++
    "hit $_"
} | fastfs rg '^hit' | ForEach-Object { $observedReads.Add($streamingState.Read) })
if (-not [Linq.Enumerable]::SequenceEqual($observedReads, [int[]]@(1, 2, 3))) {
    throw 'rg のテキスト入力がストリーミング処理されていません'
}
$streamingState.Read = 0
$chainedText = @(fastfs cat $batchTextPath | ForEach-Object {
    $streamingState.Read++
    $_
} | fastfs rg '^line-' | head 1)
if ($chainedText.Count -ne 1 -or $streamingState.Read -ne 1) {
    throw 'rg のテキスト検索から FastFs 上流への停止伝播が不正です'
}
Write-Output 'FastFs のスモークテストに成功しました'
