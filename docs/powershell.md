# PowerShell と CLI の使い方

[PowerShell モジュールのインストール](../README.md#補足powershell-で使う場合)後、`fastfs --version` でバージョンを確認できます。

## PowerShell モジュール

```powershell
fastfs ls . -R
fastfs touch .\memo.txt
fastfs find . -name '*.txt'
fastfs find . -name '*.txt' | fastfs cat
fastfs sed -n '10,20p' .\memo.txt

fastfs rg -n 'pattern' .
fastfs rg -n -C 3 -g '*.rs' 'pattern' .\crates
fastfs rg -n 'pattern' .\logs.zst
command --help | fastfs rg 'pattern'
fastfs rg -n 'pattern' . | head -c 8000
```

`ls`、`touch`、`find` はPowerShellオブジェクトを返します。`cat`、`sed`、`rg` は文字列を返します。

`sed` は読み取り専用で、`10p`、`10,20p`、`10,$p` の行範囲表示に対応します。`-n` は推奨表記ですが省略しても同じです。

`rg`の基本オプションは`-n`、`-i`、`-S`、`-F`、`-w`、`-x`、`-A`、`-B`、`-C`、`-g`、`-m`、`-a`、`-c`、`-l`、`--hidden`、`--no-ignore`、`--follow`です。

`rg`はgzip・xz・bzip2・lz4・Zstandardを内容から自動判定し、展開しながら検索します。BrotliとLZMAは`.br`・`.lzma`の拡張子で判定します。外部の展開コマンドや追加オプションは不要です。

`rg`へのパイプ入力は、文字列なら検索対象のテキスト、`fastfs find`などが返すファイルオブジェクトなら検索対象のパスとして扱います。文字列のパスは引数で指定してください。明示的にパス引数を指定した場合はそのパスを検索し、`-`を含めるとパイプのテキストも検索します。`-f -`はパイプの各行を検索パターンとして読み込みます。

`rg`の短縮オプションは大小文字を区別します。`-A`は後方文脈、`-C`は前後文脈、`-c`は一致行数、`-l`は一致ファイル名です。従来の`-AfterContext`・`-Count`・`-FilesWithMatches`も使えます。

`-v`・`-o`、複数の`-e`・`-f`、`-U`、PCRE2の`-P`、`--json`・`--replace`、`--files`・`-t`・`-T`、`--count-matches`・`--files-without-match`・`-q`、`--encoding`に対応します。`--replace`は出力だけを変更し、ファイルは書き換えません。組み込みのファイル種類は`--type-list`で確認でき、`--type-add 'TYPE:GLOB'`で追加できます。

検索の`$LASTEXITCODE`は、一致ありが0、一致なしが1、エラーが2です。`RIPGREP_CONFIG_PATH`は読み込みません。

`head -c` は Unicode 文字数単位で切り詰め、FastFs の上流処理も協調停止します。

## 単体 CLI と常駐版

PowerShell モジュールとは別に、単体で動く Windows x64 版 `fastfs.exe` もあります。
ソースからビルドすると `dist\FastFs\fastfs.exe` に生成されます。インストール後は次のように cmd.exe から直接呼べます（PATH は変更しません）。

```bat
"%USERPROFILE%\PowerShell\Modules\FastFs\bin\fastfs.exe" rg -n "pattern" .
```

Codex の Windows 環境では、単独の読み取りや検索に `exec_command` の `shell` として `cmd.exe` を指定すれば、PowerShell を起動せずに実行できます。
cmd.exe では引数に二重引用符を使います。EXE の出力は UTF-8 のテキストで、`ls`・`find`・`touch` はパスを1行ずつ返します。PowerShell オブジェクトや `head -c` を使う場合は、PowerShell モジュールを使ってください。
Codex の `exec_command → cmd.exe` で引用符が余分にエスケープされる環境では、サブコマンドの前に `--codex-cmd` を付けます。通常の cmd.exe や PowerShell からの起動では不要です。

Windows サインイン時から常駐させる場合は、ビルド後に `.\startup.ps1 Install` を実行します。
現在のユーザーの `%LOCALAPPDATA%\FastFs\Startup` にインストールし、すぐに起動します。以後は Windows が起動するため Codex 側で起動する必要はありません。MCP やネットワークは使いません。
ファイル読み取り専用の常駐経路は `fastfs.exe --resident rg -n pattern .`（Codex の引用符対応は `--codex-cmd --resident`）です。EXE はローカルの名前付きパイプで要求し、常駐側が順番に実行します。検索対象はファイルで、パイプ入力の検索や `touch` には従来の単発モードを使います。
`.\startup.ps1 Status` で登録と起動状態を確認でき、`.\startup.ps1 Uninstall` で常駐アプリだけを停止・削除できます。

```bat
dist\FastFs\fastfs.exe --codex-cmd rg -n "fn execute" "source files\main.rs"
```

## ソースからの導入と削除

ソースからビルドする場合は、Rustと.NET 10 SDKを用意し、リポジトリ内で次のコマンドを実行します。

```powershell
pwsh -NoProfile -File .\install.ps1
```

グローバル導入したFastFsの全バージョンは、次のコマンドで削除できます。

```powershell
pwsh -NoProfile -File .\uninstall.ps1
```

MCP の登録も削除する場合は、登録先に合わせて `codex mcp remove fastfs` または `claude mcp remove --scope user fastfs` を実行します。

## PowerShell モジュールの速度比較（FastFs 0.7.0）

以下は 0.7.0 リリース時の測定結果です。
0.9.1 の検索速度は [`rg` の速度比較（0.7.0 と 0.9.1）](releases/v0.9.1.md#fastfs-rg-の速度比較) を参照してください。

i7-14700KF、PowerShell 7.6.3、.NET 10.0.9で、モジュール読込を除外し、ウォームアップ後の実行時間の中央値を比較しています。
Rustなどのビルドと重なった計測は除外して再測定しています。

| 処理 | FastFs 0.7.0 | 比較対象 | 速い方 |
| --- | ---: | ---: | --- |
| 2,000件の一覧を文字列化 | 55.60 ms | PowerShell：392.56 ms | FastFs（7.06倍） |
| 2,000ファイルから名前で1,000件を抽出 | 6.28 ms | PowerShell：26.64 ms | FastFs（4.24倍） |
| 約5 MiB、20,000行の全体読取 | 36.12 ms | PowerShell：99.62 ms | FastFs（2.76倍） |
| 500ファイルの更新日時を変更 | 103.83 ms | PowerShell：600.97 ms | FastFs（5.79倍） |
| `sed`で19,000〜19,020行を抽出 | 1.26 ms | PowerShell：88.95 ms | FastFs（70.81倍） |
| Cargoレジストリを正規表現で検索 | 1,914.41 ms | ripgrep 15.2.0：2,498.80 ms | FastFs（1.31倍） |
| 同じ検索を`head -c 8000`で制限 | 1,755.03 ms | ripgrep 15.2.0：2,501.27 ms | FastFs（1.43倍） |

FastFsはPowerShell内で動く一方、ripgrepはコマンドごとに外部プロセスを起動するため、実際の利用と同じく`rg.exe`の起動時間を含めています。
値は実行環境やファイル構成によって変動します。
