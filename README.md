# FastFs

FastFs は、Windows でファイルの検索や読み取りを高速に行う Rust 製ツールです。
Codex や Claude Code には MCP 版をおすすめします。

## MCP のセットアップ

Windows x64 で [install-mcp.cmd](https://github.com/Hir3355/fastfs/releases/latest/download/install-mcp.cmd) をダウンロードし、ダブルクリックします。
最新版が `%USERPROFILE%\FastFs` に入ります。
PowerShell 7 のインストールは不要です。

次に、コマンドプロンプトで使っているエージェントの登録コマンドを実行します。

### Codex

```bat
codex mcp add fastfs -- "%USERPROFILE%\FastFs\fastfs.exe" mcp
```

### Claude Code

```bat
claude mcp add --scope user fastfs -- "%USERPROFILE%\FastFs\fastfs.exe" mcp
```

エージェントを再起動すると、FastFs が自動で起動します。
更新するときはエージェントを終了し、同じインストーラーを再実行します。

## 使用例

エージェントに次のように依頼できます。

> FastFs で `src` 以下の Rust ファイルから `TODO` を探して、ファイル名と行番号を教えて。

MCP 版は読み取り専用です。
対象はワークスペース内に限らず、実行ユーザーが読めるファイルに及びます。

普段から FastFs を優先するには、`AGENTS.md` または `CLAUDE.md` に次の指示を追加します。

```md
Prefer the FastFs MCP tools for reading and searching files:
- Use ls to list directories and find to locate files by name.
- Use cat to read a file, sed to read a line range, and rg to search file contents.
```

## 補足：PowerShell で使う場合

ターミナルで `fastfs` コマンドを使いたい場合は、PowerShell 7.6 以降でモジュールをインストールします。

```powershell
irm https://github.com/Hir3355/fastfs/releases/latest/download/install-release.ps1 | iex
```

```powershell
fastfs find . -name '*.txt'
fastfs sed -n '10,20p' .\memo.txt
fastfs rg -n 'TODO' .\src
```

[PowerShell と CLI の使い方](docs/powershell.md) | [rg の速度比較（0.7.0 と 0.9.1）](docs/releases/v0.9.1.md#fastfs-rg-の速度比較) | [変更履歴](CHANGELOG.md)
