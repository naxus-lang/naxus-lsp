# naxus-lsp

[naxus-lang](https://github.com/naxus-lang) の **Language Server**（`.nx`）。設計は [naxus-docs `adr/lsp`](https://github.com/naxus-lang/naxus-docs/tree/main/adr/lsp)。

診断は **`naxus-syntax`**（[`naxus-compiler` タグ `naxus-syntax-v0.1.0`](https://github.com/naxus-lang/naxus-compiler/releases/tag/naxus-syntax-v0.1.0)）のみから取得する。MVP は **赤波線（`textDocument/publishDiagnostics`）** のみ。

## ビルド

```sh
mise trust   # 初回
mise install
mise run build
```

バイナリ: `target/debug/naxus-lsp`（stdio で LSP）。

## プロジェクトモデル

- コンパイラと同様、**`main.nx` をエントリ**に `load_program` → `resolve` → `check` する。
- ワークスペースルート、または開いている `.nx` から親へ辿って `main.nx` を探す。
- **編集中のファイル**はバッファから構文チェック。意味解析・import は **保存済みディスク**（他ファイルの未保存変更は反映されない）。

## VS Code / Cursor

[`editors/vscode`](editors/vscode/) の拡張が `naxus-lsp` を起動する。開発時は `mise run build` 後、拡張の `server.path` で `../../target/debug/naxus-lsp` を指す。

## 関連

| リポジトリ | 役割 |
|-----------|------|
| [naxus-docs](https://github.com/naxus-lang/naxus-docs) | ADR・GLOSSARY |
| [naxus-compiler](https://github.com/naxus-lang/naxus-compiler) | コンパイラ + `naxus-syntax` |