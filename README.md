# FastFs

FastFs は、Rust のファイル操作を PowerShell プロセス内で実行する Windows 向けモジュールです。`fastfs` で Linux 風のファイル操作と高速なテキスト検索を使えるようになります。
通常のコマンドとしてだけでなく、Claude Code や Codex などのコーディングエージェント向けツールとしても使えます。

## インストール

PowerShell 7.6以降が必要です。

```powershell
irm https://github.com/Hir3355/fastfs/releases/latest/download/install-release.ps1 | iex
```

ソースからビルドする場合は、Rustと.NET 10 SDKを用意し、リポジトリ内で次のコマンドを実行します。

```powershell
pwsh -NoProfile -File .\install.ps1
```

グローバル導入したFastFsの全バージョンは、リポジトリ内で次のコマンドを実行すると削除できます。

```powershell
pwsh -NoProfile -File .\uninstall.ps1
```

## 使用例

```powershell
fastfs ls . -R
fastfs touch .\memo.txt
fastfs find . -name '*.txt'
fastfs find . -name '*.txt' | fastfs cat
fastfs sed -n '10,20p' .\memo.txt

fastfs rg -n 'pattern' .
fastfs rg -n -C 3 -g '*.rs' 'pattern' .\crates
fastfs rg -n 'pattern' .\logs.zst
fastfs rg -n 'pattern' . | head -c 8000
```

`ls`、`touch`、`find` はPowerShellオブジェクトを返します。`cat`、`sed`、`rg` は文字列を返します。

`sed` は読み取り専用で、`10p`、`10,20p`、`10,$p` の行範囲表示に対応します。`-n` は推奨表記ですが省略しても同じです。

`rg`の主なオプションは`-n`、`-i`、`-S`、`-F`、`-w`、`-x`、`-C`、`-B`、`-AfterContext`、`-g`、`-m`、`-Hidden`、`-NoIgnore`、`-Follow`、`-Text`、`-FilesWithMatches`、`-Count`です。

`rg`はZstandard圧縮されたテキストを内容から自動判定し、展開しながら検索します。`.zst`以外の拡張子でも追加オプションは不要です。

`head -c` は Unicode 文字数単位で切り詰め、FastFs の上流処理も協調停止します。PowerShell では、後方文脈・件数・ファイル名のみにはそれぞれ `-AfterContext`、`-Count`、`-FilesWithMatches` を使います。

## コーディングエージェントで使う場合

FastFs の利用規則は、必要なときだけ呼び出すスキルではなく、リポジトリで常時参照される `AGENTS.md` または `CLAUDE.md` に書くことを推奨します。
Codex などでは `AGENTS.md`、Claude Code では `CLAUDE.md` に、次のような指示を追加します。

```md
## FastFs

- Assume PowerShell is the shell for this workspace.
- Treat FastFs as a globally installed, in-process PowerShell module.
- Prefer FastFs over external `ls`, `find`, `cat`, `sed`, `rg`, and `head` utilities or PowerShell alternatives whenever FastFs supports the required operation.
- Use `fastfs ls` for directory listings.
- Use `fastfs find ROOT -name 'PATTERN'` for recursive filename searches.
- Use `fastfs cat FILE` to read an entire text file.
- Use `fastfs sed -n 'START,ENDp' FILE` to read a line range.
- Use `fastfs rg -n 'PATTERN' PATH...` for content searches.
- Use `fastfs touch FILE...` to create empty files or update modification times.
- To limit output by character count, use `COMMAND 2>&1 | Out-String -Stream -Width 200 | head -c CHARACTERS`.
- Treat results from `fastfs ls`, `fastfs find`, and `fastfs touch` as objects and use properties such as `Path`, `Name`, and `Length` instead of parsing formatted text.
- Use PowerShell commands or editing tools for unsupported operations such as deletion, copying, moving, and general text editing.
```

ワイルドカードと検索パターンは、PowerShell に解釈されないよう単一引用符で囲みます。
FastFs は PowerShell の構文を置き換えないため、パイプライン、`2>&1`、変数、スクリプトブロックは通常どおり利用できます。

## 速度比較

i7-14700KF、PowerShell 7.6.3、.NET 10.0.9で、モジュール読込を除外し、ウォームアップ後の実行時間の中央値を比較しています。
Rustなどのビルドと重なった計測は除外して再測定しています。

| 処理 | FastFs | 比較対象 | 速い方 |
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
