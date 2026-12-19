# naxus-lsp

[naxus-lang](https://github.com/naxus-lang) の **Language Server**（`.nx`）。設計は [naxus-docs `adr/lsp`](https://github.com/naxus-lang/naxus-docs/tree/main/adr/lsp)。

診断は **`naxus-syntax`** のみから取得する（[`adr/lsp/0001`](https://github.com/naxus-lang/naxus-docs/blob/main/adr/lsp/0001-diagnostics-from-naxus-syntax.md) — parser を LSP 側に複製しない）。**開発用 `Cargo.toml` は sibling の [`naxus-compiler`](../naxus-compiler) を `path` 依存**にしており、コンパイラと同じ意味解析（`struct` の **`field?: T`** / **`List<string>`・`Map<string,V>`** / **`Json.decode<Struct>`** と **`Json.decode<List<Struct>>`** / **`object`**・**`namespace`** / 同じ式で完結するジェネリック object / 組み込み `Kv` / [所有権 MVP](https://github.com/naxus-lang/naxus-docs/blob/main/adr/compiler/0013-ownership-static-check-mvp.md) など）がそのまま赤波線に出る。単体 clone 時は `path` を Git タグ（例: `naxus-syntax-v0.1.0`）に差し替える。TextMate の色分けは [`adr/lsp/0002`](https://github.com/naxus-lang/naxus-docs/blob/main/adr/lsp/0002-syntax-highlighting-builtins.md)。

M24 の構成とスコープの診断には共有の naxus-syntax を使用します。`Http.` と `Sse.`、型を明示した HttpServer・HttpOptions・HttpsOptions・HttpRequest・WebSocketConnection・WebSocketBinary のメンバー、`providers: [` に続く設定関数を補完します。補完候補の自動 import は行いません。

M23・M23.5 の Subject、Observable、Subscription を型候補に追加しました。ローカル変数に対する subscribe、mergeMap、switchMap、debounce、throttle、toAsyncStream、nextFrom、unsubscribe などの補完と、購読専用の値への発行や移動済みハンドルの診断に共有の naxus-syntax を使用します。

M22 の `Task.` に対して all、spawn、run、yield を補完し、型位置では Future と Task を提示します。関数型、クロージャ、分割代入、未 await や二重取得の診断は共有の naxus-syntax が担当します。組み込み Tuple は廃止しました。

M21 の Thread、Parallel、MemoryOrder、Thread.scope の引数、new で作成した Atomic、Mutex、Channel、ThreadPool のメソッド候補を共有パーサから取得します。借用とメモリ順序の誤りは共有の意味解析で診断します。

診断に加え、`offsetOf<Row>("…")` の引用符内では保存済みプロジェクトのフィールドを補完します。具体化したジェネリック struct にも対応します。

`Ref<T>`、`MutRef<T>`、`Ptr<T>` の型候補と、型付きの参照引数や単純なローカル参照に対するドット入力時のフィールド補完に対応します。候補は共有パーサと保存済みの型宣言から取得します。`view` の宣言を色分けし、型付き引数と `new` で構築したローカルのフィールドを補完します。最後の使用までの借用競合と、参照返却・view の保持に関する診断にはコンパイラの意味解析を使います。

`Arena.` と `Pool.` の with、同期ブロックの引数に対する確保・操作メソッドを補完します。領域の所有値の移動、借用中の reserve、Pool の要素制限は共有の naxus-syntax で検査します。

`extern "C"` の宣言、@BorrowedFrom、@CountedBy、NULL 判定と借用競合を共有の naxus-syntax で検査します。型注釈のコロンに続けて NativeHandle、CInt、CUInt、CSize、CStr、CBytes、CStrArray の候補を表示します。C ヘッダとの照合は行いません。

`Fields.` と `Field.` で構造体の展開に使う候補を表示します。投影した行型と NativeHandle のメソッド引数の借用は共有の意味解析で検査します。

## ビルド

```sh
mise trust   # 初回
mise install
mise run build
```

バイナリ: `target/debug/naxus-lsp`（stdio で LSP）。

## CI

[GitHub Actions](https://github.com/naxus-lang/naxus-lsp/actions/workflows/ci.yml) はブランチへの push、プルリクエスト、手動実行で起動します。

- macOS と Linux で `mise.toml` 指定の Rust を使い、`cargo build --locked` と `cargo test --locked` を実行します。
- VS Code 拡張は Linux と Node.js 24 で `npm ci`、`npm run compile` を実行し、起動ファイルと TextMate 文法の JSON を確認します。

CI でも `naxus-lsp` と `naxus-compiler` を同じ親ディレクトリに配置します。共有の解析器やテスト用サンプルを更新するときは、先にコンパイラの変更を push し、[ci.yml](.github/workflows/ci.yml) の `naxus-lang/naxus-compiler` の `ref` を対応するコミット ID に更新してください。

## プロジェクトモデル

- コンパイラと同様、**`main.nx` をエントリ**に `load_program` → `resolve` → `check` する。
- CLI と同じ `naxus-syntax` で最寄りの `naxus.toml` を読み、`entry`、`src/main.nx` と `main.nx` の自動検出、`[paths]` を解決する。設定がない場合は従来どおり親方向に `main.nx` を探す。
- `src/**/*.test.nx` と `spec/**/*.spec.nx` は保存したファイルごとにテスト用 DI グラフと型を診断する。VS Code 拡張は `naxus.toml` の変更も監視する。
- **編集中のファイル**はバッファから構文チェック。意味解析・import は **保存済みディスク**（他ファイルの未保存変更は反映されない）。

## VS Code / Cursor

[`editors/vscode`](editors/vscode/) の拡張が `naxus-lsp` を起動する。開発時は `mise run build` 後、拡張の `server.path` で `../../target/debug/naxus-lsp` を指す。

## 関連

| リポジトリ | 役割 |
|-----------|------|
| [naxus-docs](https://github.com/naxus-lang/naxus-docs) | ADR・GLOSSARY |
| [naxus-compiler](https://github.com/naxus-lang/naxus-compiler) | コンパイラ + `naxus-syntax` |
